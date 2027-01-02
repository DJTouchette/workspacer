//! Turn checkpoints against real temporary repositories: capture coverage,
//! the user's index/HEAD/branch, odd names, symbolic links, skips (non-git,
//! merge/rebase, index.lock, budget before hashing), diffs, restore + undo,
//! refusal while working, linked worktrees, pruning, ref survival across
//! fetch/gc/push, the update-stream hook (approval pauses, flapping), ignored
//! files across a .gitignore change, preview-bound applies, hooks, folder and
//! letter-case collisions, nested repositories without commits, stalls,
//! ignored-file records too long to keep and ones that cannot be read, what a
//! fetch offers, checkpoints an earlier version stored as commits, and the
//! repository's bounds.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde_json::Value;
use tokio::time::Instant;

use super::git::{Budget, Capture, Repo, Skip, Untracked};
use super::*;
use crate::session::conversation::ConversationItem;
use crate::session::{PendingOwner, PendingWrite, Provider};

impl Checkpoints {
    /// [`Checkpoints::restore`] the way a client confirms one: an apply is
    /// preceded by a preview whose `previewTree` it names.
    pub(crate) async fn restore_previewed(
        &self,
        store: &SessionStore,
        db: Option<&crate::store::Db>,
        id: &str,
        mut request: RestoreRequest,
    ) -> Result<Value, CheckpointError> {
        if request.apply && request.preview_tree.is_none() {
            let preview = self
                .restore(
                    store,
                    db,
                    id,
                    RestoreRequest {
                        apply: false,
                        ..request.clone()
                    },
                )
                .await?;
            request.preview_tree = preview["previewTree"].as_str().map(str::to_owned);
        }
        self.restore(store, db, id, request).await
    }
}

/// A throwaway repository with one commit, driven by plain `git`.
pub(crate) struct Fixture {
    _dir: tempfile::TempDir,
    pub top: PathBuf,
    pub root: PathBuf,
}

pub(crate) fn git_in(dir: &Path, args: &[&str]) -> String {
    let mut cmd = Command::new("git");
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("GIT_") {
            cmd.env_remove(key);
        }
    }
    let out = cmd
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
        .env("GIT_COMMITTER_NAME", "Fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

impl Fixture {
    pub(crate) fn new() -> Self {
        Self::hashed("sha1")
    }
    /// One whose objects are named by `format` (`sha1` or `sha256`).
    fn hashed(format: &str) -> Self {
        let format = format!("--object-format={format}");
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let top = root.join("repo");
        std::fs::create_dir_all(&top).unwrap();
        git_in(
            &top,
            &[
                "init",
                "-q",
                "--template=",
                "--initial-branch=main",
                &format,
            ],
        );
        std::fs::write(top.join(".gitignore"), "ignored/\n*.log\n").unwrap();
        std::fs::write(top.join("a.txt"), "one\ntwo\nthree\n").unwrap();
        std::fs::write(top.join("b.txt"), "bee\n").unwrap();
        std::fs::write(top.join("d.txt"), "renamed later\nline\nline\nline\n").unwrap();
        git_in(&top, &["add", "-A"]);
        git_in(&top, &["commit", "-q", "-m", "initial"]);
        Self {
            _dir: dir,
            top,
            root,
        }
    }
    pub(crate) fn git(&self, args: &[&str]) -> String {
        git_in(&self.top, args)
    }
    pub(crate) fn write(&self, rel: &str, text: &str) {
        let path = self.top.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    pub(crate) fn read(&self, rel: &str) -> Option<String> {
        std::fs::read_to_string(self.top.join(rel)).ok()
    }
    pub(crate) fn refs(&self) -> Vec<String> {
        let text = self.git(&["for-each-ref", "--format=%(refname)", "refs/workspacer"]);
        text.lines().map(str::to_owned).collect()
    }
}

fn far() -> Instant {
    Instant::now() + Duration::from_secs(30)
}

fn roomy() -> Budget {
    Budget {
        max_files: 20_000,
        max_bytes: 100 * 1024 * 1024,
        deadline: far(),
    }
}

pub(super) fn fast() -> Timing {
    Timing {
        settle: Duration::from_millis(150),
        settle_max: Duration::from_secs(2),
        start_late: Duration::from_secs(5),
        lock_tries: 3,
        lock_every: Duration::from_millis(20),
    }
}

fn tree_paths(fx: &Fixture, tree: &str) -> Vec<String> {
    fx.git(&["ls-tree", "-r", "-z", "--name-only", tree])
        .split('\0')
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .collect()
}

/// A store with checkpoints on, fast timing, and a managed session in `cwd`.
pub(super) fn session(cwd: &Path, id: &str) -> (SessionStore, ConversationStore) {
    let store = SessionStore::new();
    let conv = ConversationStore::new();
    store.checkpoints().set_timing(fast());
    spawn(store.clone(), conv.clone());
    store.register_managed(id, cwd.to_str().unwrap(), Provider::Codex);
    (store, conv)
}

pub(super) fn mode(store: &SessionStore, id: &str, mode: SessionMode) {
    let write = match mode {
        SessionMode::Approval => PendingWrite::Park(
            PendingOwner::Primary,
            crate::session::Pending::Approval {
                tool: Some("Bash".into()),
                summary: None,
                raw: serde_json::json!({}),
            },
        ),
        SessionMode::Input => PendingWrite::Resolve(PendingOwner::Primary),
        _ => PendingWrite::Keep,
    };
    store
        .set_managed_mode(id, mode, write)
        .expect("session row");
}

/// Wait for `probe` on the session's list to hold.
pub(super) async fn until_list(
    store: &SessionStore,
    id: &str,
    probe: impl Fn(&Value) -> bool,
) -> Value {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        let list = store.checkpoints().list(store, None, id).await.unwrap();
        if probe(&list) {
            return list;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out; last list: {list:#}"
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

pub(super) fn complete_turns(list: &Value) -> Vec<Value> {
    list["turns"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["complete"] == true)
        .cloned()
        .collect()
}

/// One whole turn: work in `Responding`, then back to `Input` and wait for
/// the end capture. Returns the turn number.
pub(super) async fn turn(store: &SessionStore, id: &str, work: impl FnOnce()) -> u64 {
    let newest = |l: &Value| {
        complete_turns(l)
            .iter()
            .filter_map(|t| t["turn"].as_u64())
            .max()
            .unwrap_or(0)
    };
    let before = newest(&store.checkpoints().list(store, None, id).await.unwrap());
    mode(store, id, SessionMode::Responding);
    // The start capture runs before the agent's first write.
    until_working(store, id).await;
    work();
    mode(store, id, SessionMode::Input);
    let list = until_list(store, id, |l| newest(l) > before && l["working"] == false).await;
    newest(&list)
}

/// Wait until the worker has taken the start snapshot of the current turn.
pub(super) async fn until_working(store: &SessionStore, id: &str) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let slot = store.checkpoints().slot(id);
        let started = {
            let state = slot.state.lock().unwrap();
            state.active.is_some() || !state.skipped.is_empty()
        };
        if started {
            return;
        }
        assert!(std::time::Instant::now() < deadline, "no start capture");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[test]
fn session_ids_that_cannot_name_a_ref_are_refused() {
    for good in ["abc", "a1-b2_c3.d4", "019a-uuid-like", "rollout.2026"] {
        assert!(valid_session_ref(good), "{good}");
    }
    for bad in [
        "", "..", "a..b", ".hidden", "trail.", "x.lock", "a/b", "a\\b", "a b", "a:b", "a~1", "a^",
        "a?", "a*", "a[", "@{u}", "a\nb",
    ] {
        assert!(!valid_session_ref(bad), "{bad:?}");
    }
    assert!(!valid_session_ref(&"x".repeat(129)));
}

#[tokio::test]
async fn capture_covers_every_kind_of_file_and_skips_ignored_ones() {
    let fx = Fixture::new();
    fx.write("a.txt", "one\nTWO\nthree\n");
    std::fs::remove_file(fx.top.join("b.txt")).unwrap();
    fx.git(&["mv", "d.txt", "e.txt"]);
    fx.write("nested/deep/new.txt", "fresh\n");
    std::fs::write(fx.top.join("blob.bin"), [0u8, 159, 146, 150, 0, 1, 2]).unwrap();
    fx.write("ignored/secret.txt", "ignored\n");
    fx.write("debug.log", "ignored too\n");
    let repo = Repo::discover(&fx.top, far()).await.unwrap();
    assert_eq!(repo.top, fx.top);
    let tree = repo
        .snapshot_tree(&roomy(), 3, Duration::from_millis(10), Capture::default())
        .await
        .unwrap()
        .tree;
    let paths = tree_paths(&fx, &tree);
    for present in [
        ".gitignore",
        "a.txt",
        "e.txt",
        "nested/deep/new.txt",
        "blob.bin",
    ] {
        assert!(
            paths.contains(&present.to_owned()),
            "{present} missing: {paths:?}"
        );
    }
    for absent in ["b.txt", "d.txt", "ignored/secret.txt", "debug.log"] {
        assert!(
            !paths.contains(&absent.to_owned()),
            "{absent} present: {paths:?}"
        );
    }
    assert_eq!(
        fx.git(&["cat-file", "-p", &format!("{tree}:a.txt")]),
        "one\nTWO\nthree"
    );
}

#[tokio::test]
async fn the_users_index_head_branch_and_stash_are_untouched() {
    let fx = Fixture::new();
    fx.write("staged.txt", "staged\n");
    fx.git(&["add", "staged.txt"]);
    fx.write("a.txt", "unstaged edit\n");
    fx.write("stashed.txt", "x\n");
    fx.git(&[
        "stash",
        "push",
        "-q",
        "-u",
        "-m",
        "keep-me",
        "--",
        "stashed.txt",
    ]);
    let index_before = std::fs::read(fx.top.join(".git/index")).unwrap();
    let head = fx.git(&["rev-parse", "HEAD"]);
    let branch = fx.git(&["symbolic-ref", "HEAD"]);
    let stash = fx.git(&["stash", "list"]);
    let status = fx.git(&["status", "--porcelain=v1", "-z"]);

    let id = "sess-untouched";
    let (store, _conv) = session(&fx.top, id);
    turn(&store, id, || fx.write("agent.txt", "agent\n")).await;
    let list = store.checkpoints().list(&store, None, id).await.unwrap();
    let t = complete_turns(&list)[0]["turn"].as_u64().unwrap();
    store
        .checkpoints()
        .restore_previewed(
            &store,
            None,
            id,
            RestoreRequest {
                turn: Some(t),
                undo: None,
                apply: true,
                preview_tree: None,
            },
        )
        .await
        .unwrap();

    assert_eq!(
        std::fs::read(fx.top.join(".git/index")).unwrap(),
        index_before
    );
    assert_eq!(fx.git(&["rev-parse", "HEAD"]), head);
    assert_eq!(fx.git(&["symbolic-ref", "HEAD"]), branch);
    assert_eq!(fx.git(&["stash", "list"]), stash);
    assert_eq!(fx.git(&["status", "--porcelain=v1", "-z"]), status);
    assert!(
        !std::fs::read_dir(fx.top.join(".git")).unwrap().any(|e| e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("workspacer-checkpoint")),
        "temporary indexes are removed"
    );
}

#[tokio::test]
async fn a_folder_that_is_not_a_repository_is_skipped_with_its_reason() {
    let dir = tempfile::tempdir().unwrap();
    let id = "sess-plain";
    let (store, _conv) = session(dir.path(), id);
    let list = store.checkpoints().list(&store, None, id).await.unwrap();
    assert_eq!(list["available"], false);
    assert_eq!(list["reason"], "not a git repository");
    mode(&store, id, SessionMode::Responding);
    mode(&store, id, SessionMode::Input);
    let list = until_list(&store, id, |l| !l["skipped"].as_array().unwrap().is_empty()).await;
    assert_eq!(list["skipped"][0]["reason"], "not a git repository");
    assert_eq!(list["skipped"][0]["phase"], "start");
}

#[tokio::test]
async fn merges_rebases_cherry_picks_and_reverts_in_progress_are_skipped() {
    let fx = Fixture::new();
    let repo = Repo::discover(&fx.top, far()).await.unwrap();
    for (marker, dir) in [
        ("MERGE_HEAD", false),
        ("CHERRY_PICK_HEAD", false),
        ("REVERT_HEAD", false),
        ("rebase-merge", true),
        ("rebase-apply", true),
    ] {
        let path = fx.top.join(".git").join(marker);
        if dir {
            std::fs::create_dir(&path).unwrap();
        } else {
            std::fs::write(&path, "0000000000000000000000000000000000000000\n").unwrap();
        }
        let skip = repo
            .snapshot_tree(&roomy(), 0, Duration::ZERO, Capture::default())
            .await
            .unwrap_err();
        assert!(skip.0.contains("in progress"), "{marker}: {skip}");
        if dir {
            std::fs::remove_dir(&path).unwrap();
        } else {
            std::fs::remove_file(&path).unwrap();
        }
    }
    repo.snapshot_tree(&roomy(), 0, Duration::ZERO, Capture::default())
        .await
        .unwrap();
}

#[tokio::test]
async fn an_index_lock_is_waited_out_then_skipped() {
    let fx = Fixture::new();
    let repo = Repo::discover(&fx.top, far()).await.unwrap();
    let lock = fx.top.join(".git/index.lock");
    std::fs::write(&lock, "").unwrap();
    let skip = repo
        .snapshot_tree(&roomy(), 3, Duration::from_millis(10), Capture::default())
        .await
        .unwrap_err();
    assert!(skip.0.contains("index.lock"), "{skip}");
    // Released while we retry: the capture goes ahead.
    let release = {
        let lock = lock.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(60)).await;
            std::fs::remove_file(lock).unwrap();
        })
    };
    repo.snapshot_tree(&roomy(), 50, Duration::from_millis(10), Capture::default())
        .await
        .unwrap();
    release.await.unwrap();
}

#[tokio::test]
async fn the_budget_is_enforced_before_anything_is_hashed() {
    let fx = Fixture::new();
    for n in 0..30 {
        fx.write(
            &format!("build/out-{n}.o"),
            &format!("unique object {n} 7f3a\n"),
        );
    }
    let probe = fx.git(&["hash-object", "build/out-7.o"]);
    let repo = Repo::discover(&fx.top, far()).await.unwrap();
    let skip = repo
        .snapshot_tree(
            &Budget {
                max_files: 10,
                ..roomy()
            },
            0,
            Duration::ZERO,
            Capture::default(),
        )
        .await
        .unwrap_err();
    assert!(skip.0.contains("file budget"), "{skip}");
    let exists = Command::new("git")
        .args(["cat-file", "-e", &probe])
        .current_dir(&fx.top)
        .status()
        .unwrap();
    assert!(!exists.success(), "a skipped capture hashed nothing");

    // Size: one big file over a 1 MB budget.
    std::fs::write(fx.top.join("big.bin"), vec![7u8; 2 * 1024 * 1024]).unwrap();
    let skip = repo
        .snapshot_tree(
            &Budget {
                max_bytes: 1024 * 1024,
                ..roomy()
            },
            0,
            Duration::ZERO,
            Capture::default(),
        )
        .await
        .unwrap_err();
    assert!(skip.0.contains("size budget"), "{skip}");

    // Time: a deadline already passed.
    let skip = repo
        .snapshot_tree(
            &Budget {
                deadline: Instant::now(),
                ..roomy()
            },
            0,
            Duration::ZERO,
            Capture::default(),
        )
        .await
        .unwrap_err();
    assert!(skip.0.contains("time budget"), "{skip}");
}

#[tokio::test]
async fn a_turn_diff_lists_every_change_and_its_patch() {
    let fx = Fixture::new();
    let id = "sess-diff";
    let (store, _conv) = session(&fx.top, id);
    let t = turn(&store, id, || {
        fx.write("a.txt", "one\n2\nthree\nfour\n");
        std::fs::remove_file(fx.top.join("b.txt")).unwrap();
        std::fs::rename(fx.top.join("d.txt"), fx.top.join("e.txt")).unwrap();
        fx.write("c.txt", "new file\n");
        std::fs::write(fx.top.join("pic.bin"), [0u8, 1, 2, 3, 0, 255]).unwrap();
        fx.write("ignored/x.txt", "never\n");
    })
    .await;
    let list = store.checkpoints().list(&store, None, id).await.unwrap();
    let summary = &complete_turns(&list)[0];
    assert_eq!(summary["files"], 6, "{summary}");
    let diff = store
        .checkpoints()
        .turn_diff(&store, None, id, t)
        .await
        .unwrap();
    let files = diff["files"].as_array().unwrap();
    let find = |path: &str| {
        files
            .iter()
            .find(|f| f["path"] == path)
            .unwrap_or_else(|| panic!("{path} missing: {files:#?}"))
            .clone()
    };
    let a = find("a.txt");
    assert_eq!(a["status"], "modified");
    assert_eq!(
        (a["insertions"].as_u64(), a["deletions"].as_u64()),
        (Some(2), Some(1))
    );
    assert_eq!(find("b.txt")["status"], "deleted");
    assert_eq!(find("c.txt")["status"], "added");
    let e = find("e.txt");
    assert_eq!(e["status"], "renamed");
    assert_eq!(e["oldPath"], "d.txt");
    assert_eq!(find("pic.bin")["binary"], true);
    assert!(!files.iter().any(|f| f["path"] == "ignored/x.txt"));
    let patch = diff["patch"].as_str().unwrap();
    assert!(patch.contains("+four"), "{patch}");
    assert!(patch.contains("-two"), "{patch}");
    assert_eq!(diff["truncated"], false);
    assert_eq!(diff["headMoved"], false);
    assert!(matches!(
        store.checkpoints().turn_diff(&store, None, id, 999).await,
        Err(CheckpointError::NotFound(_))
    ));
}

#[tokio::test]
async fn a_patch_over_the_cap_is_truncated() {
    let fx = Fixture::new();
    let repo = Repo::discover(&fx.top, far()).await.unwrap();
    let before = repo
        .snapshot_tree(&roomy(), 0, Duration::ZERO, Capture::default())
        .await
        .unwrap()
        .tree;
    let big: String = (0..40_000)
        .map(|n| format!("line {n} of a big file\n"))
        .collect();
    fx.write("big.txt", &big);
    let after = repo
        .snapshot_tree(&roomy(), 0, Duration::ZERO, Capture::default())
        .await
        .unwrap()
        .tree;
    let (patch, truncated) = repo.patch(&before, &after, 64 * 1024, far()).await.unwrap();
    assert!(truncated);
    assert!(patch.len() <= 64 * 1024);
    assert!(patch.ends_with('\n'));
}

#[tokio::test]
async fn a_head_that_moves_during_the_turn_is_reported() {
    let fx = Fixture::new();
    let id = "sess-head";
    let (store, _conv) = session(&fx.top, id);
    let t = turn(&store, id, || {
        fx.write("a.txt", "committed by the agent\n");
        fx.git(&["commit", "-q", "-am", "agent commit"]);
        fx.write("later.txt", "uncommitted\n");
    })
    .await;
    let diff = store
        .checkpoints()
        .turn_diff(&store, None, id, t)
        .await
        .unwrap();
    assert_eq!(diff["headMoved"], true);
    let preview = store
        .checkpoints()
        .restore_previewed(
            &store,
            None,
            id,
            RestoreRequest {
                turn: Some(t),
                undo: None,
                apply: false,
                preview_tree: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(preview["headMoved"], true);
}

#[tokio::test]
async fn restore_puts_files_back_and_undo_puts_them_all_back_again() {
    let fx = Fixture::new();
    let id = "sess-restore";
    let (store, _conv) = session(&fx.top, id);
    fx.write("user-before.txt", "the user's own file\n");
    let t = turn(&store, id, || {
        fx.write("a.txt", "agent rewrote a\n");
        std::fs::remove_file(fx.top.join("b.txt")).unwrap();
        fx.write("c.txt", "agent created c\n");
        std::fs::rename(fx.top.join("d.txt"), fx.top.join("e.txt")).unwrap();
        fx.write("dir/inner/f.txt", "agent nested\n");
        fx.write("ignored/build.txt", "ignored output\n");
    })
    .await;
    // The user edits between turns, outside any turn.
    fx.write("user-before.txt", "edited by the user later\n");
    let before_restore = snapshot_files(&fx);

    let preview = store
        .checkpoints()
        .restore_previewed(
            &store,
            None,
            id,
            RestoreRequest {
                turn: Some(t),
                undo: None,
                apply: false,
                preview_tree: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(preview["applied"], false);
    let set = |key: &str| -> Vec<String> {
        let mut v: Vec<String> = preview[key]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p.as_str().unwrap().to_owned())
            .collect();
        v.sort();
        v
    };
    assert_eq!(set("restore"), vec!["a.txt", "user-before.txt"]);
    assert_eq!(set("delete"), vec!["c.txt", "dir/inner/f.txt", "e.txt"]);
    assert_eq!(set("recreate"), vec!["b.txt", "d.txt"]);
    assert_eq!(
        preview["outsideChanges"],
        serde_json::json!(["user-before.txt"]),
        "{preview:#}"
    );
    assert_eq!(
        snapshot_files(&fx),
        before_restore,
        "a preview changes nothing"
    );

    let applied = store
        .checkpoints()
        .restore_previewed(
            &store,
            None,
            id,
            RestoreRequest {
                turn: Some(t),
                undo: None,
                apply: true,
                preview_tree: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(applied["applied"], true);
    let undo = applied["undo"].as_str().unwrap().to_owned();
    assert_eq!(fx.read("a.txt").unwrap(), "one\ntwo\nthree\n");
    assert_eq!(fx.read("b.txt").unwrap(), "bee\n");
    assert!(fx.read("d.txt").is_some());
    assert!(fx.read("c.txt").is_none() && fx.read("e.txt").is_none());
    assert!(!fx.top.join("dir").exists(), "emptied folders go too");
    assert_eq!(fx.read("user-before.txt").unwrap(), "the user's own file\n");
    assert_eq!(
        fx.read("ignored/build.txt").unwrap(),
        "ignored output\n",
        "ignored files are never touched"
    );

    let undone = store
        .checkpoints()
        .restore_previewed(
            &store,
            None,
            id,
            RestoreRequest {
                turn: None,
                undo: Some(undo),
                apply: true,
                preview_tree: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(undone["applied"], true);
    assert_eq!(snapshot_files(&fx), before_restore, "undo is complete");
    let list = store.checkpoints().list(&store, None, id).await.unwrap();
    assert_eq!(list["restores"].as_array().unwrap().len(), 2);
}

/// Every file under the work tree (not .git) with its content or link target.
fn snapshot_files(fx: &Fixture) -> std::collections::BTreeMap<String, String> {
    fn walk(top: &Path, dir: &Path, out: &mut std::collections::BTreeMap<String, String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let rel = path
                .strip_prefix(top)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            if rel == ".git" {
                continue;
            }
            let meta = std::fs::symlink_metadata(&path).unwrap();
            if meta.file_type().is_symlink() {
                out.insert(
                    rel,
                    format!("-> {}", std::fs::read_link(&path).unwrap().display()),
                );
            } else if meta.is_dir() {
                walk(top, &path, out);
            } else {
                out.insert(
                    rel,
                    String::from_utf8_lossy(&std::fs::read(&path).unwrap()).into_owned(),
                );
            }
        }
    }
    let mut out = std::collections::BTreeMap::new();
    walk(&fx.top, &fx.top, &mut out);
    out
}

#[tokio::test]
async fn odd_file_names_survive_capture_diff_restore_and_undo() {
    let fx = Fixture::new();
    let names = [
        "with space.txt",
        "-leading-dash.txt",
        "ünïcödé.txt",
        "tab\there.txt",
    ];
    #[cfg(unix)]
    let names = [&names[..], &["new\nline.txt"]].concat();
    for name in &names {
        fx.write(name, "before\n");
    }
    fx.git(&["add", "-A"]);
    fx.git(&["commit", "-q", "-m", "odd names"]);
    let id = "sess-odd";
    let (store, _conv) = session(&fx.top, id);
    let t = turn(&store, id, || {
        for name in &names {
            fx.write(name, "after\n");
        }
        fx.write("-new dash\nfile.txt", "made\n");
    })
    .await;
    let diff = store
        .checkpoints()
        .turn_diff(&store, None, id, t)
        .await
        .unwrap();
    let paths: Vec<&str> = diff["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    for name in &names {
        assert!(paths.contains(name), "{name:?} missing from {paths:?}");
    }
    let applied = store
        .checkpoints()
        .restore_previewed(
            &store,
            None,
            id,
            RestoreRequest {
                turn: Some(t),
                undo: None,
                apply: true,
                preview_tree: None,
            },
        )
        .await
        .unwrap();
    for name in &names {
        assert_eq!(fx.read(name).unwrap(), "before\n", "{name:?}");
    }
    assert!(fx.read("-new dash\nfile.txt").is_none());
    store
        .checkpoints()
        .restore_previewed(
            &store,
            None,
            id,
            RestoreRequest {
                turn: None,
                undo: Some(applied["undo"].as_str().unwrap().into()),
                apply: true,
                preview_tree: None,
            },
        )
        .await
        .unwrap();
    for name in &names {
        assert_eq!(fx.read(name).unwrap(), "after\n", "{name:?}");
    }
    assert_eq!(fx.read("-new dash\nfile.txt").unwrap(), "made\n");
}

#[cfg(unix)]
#[tokio::test]
async fn symbolic_links_are_restored_as_links_and_never_followed_out() {
    use std::os::unix::fs::symlink;
    let fx = Fixture::new();
    let outside = fx.root.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("precious.txt"), "do not touch\n").unwrap();
    std::fs::write(outside.join("b.txt"), "outside b\n").unwrap();
    let id = "sess-links";
    let (store, _conv) = session(&fx.top, id);
    let t = turn(&store, id, || {
        // A new link to a file outside the repository.
        symlink(outside.join("precious.txt"), fx.top.join("link.txt")).unwrap();
        // A tracked file replaced by a link outside.
        std::fs::remove_file(fx.top.join("a.txt")).unwrap();
        symlink(outside.join("precious.txt"), fx.top.join("a.txt")).unwrap();
        // A link to a folder outside, named like a folder that existed.
        symlink(&outside, fx.top.join("linked-dir")).unwrap();
    })
    .await;
    store
        .checkpoints()
        .restore_previewed(
            &store,
            None,
            id,
            RestoreRequest {
                turn: Some(t),
                undo: None,
                apply: true,
                preview_tree: None,
            },
        )
        .await
        .unwrap();
    assert!(std::fs::symlink_metadata(fx.top.join("link.txt")).is_err());
    assert!(std::fs::symlink_metadata(fx.top.join("linked-dir")).is_err());
    let a = std::fs::symlink_metadata(fx.top.join("a.txt")).unwrap();
    assert!(a.is_file() && !a.file_type().is_symlink());
    assert_eq!(fx.read("a.txt").unwrap(), "one\ntwo\nthree\n");
    assert_eq!(
        std::fs::read_to_string(outside.join("precious.txt")).unwrap(),
        "do not touch\n"
    );
    assert_eq!(
        std::fs::read_to_string(outside.join("b.txt")).unwrap(),
        "outside b\n"
    );
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 2);
}

#[cfg(unix)]
#[test]
fn paths_below_links_nested_repositories_or_dot_git_are_never_targets() {
    use std::os::unix::fs::symlink;
    let fx = Fixture::new();
    let outside = fx.root.join("elsewhere");
    std::fs::create_dir_all(&outside).unwrap();
    symlink(&outside, fx.top.join("via-link")).unwrap();
    std::fs::create_dir_all(fx.top.join("nested/.git")).unwrap();
    fx.write("plain/file.txt", "x");
    assert!(safe_path(&fx.top, b"via-link/x.txt").is_err());
    assert!(safe_path(&fx.top, b"nested/x.txt").is_err());
    assert!(safe_path(&fx.top, b".git/config").is_err());
    assert!(safe_path(&fx.top, b"sub/.GIT/config").is_err());
    assert!(safe_path(&fx.top, b"../escape").is_err());
    assert!(safe_path(&fx.top, b"a/../../escape").is_err());
    assert!(safe_path(&fx.top, b"/etc/passwd").is_err());
    assert!(safe_path(&fx.top, b"plain/file.txt/below").is_err());
    assert_eq!(
        safe_path(&fx.top, b"plain/file.txt").unwrap(),
        fx.top.join("plain/file.txt")
    );
    assert_eq!(
        safe_path(&fx.top, b"missing/dir/x").unwrap(),
        fx.top.join("missing/dir/x")
    );
}

#[tokio::test]
async fn submodule_contents_and_ignored_files_in_the_way_are_skipped() {
    let fx = Fixture::new();
    // An embedded repository the turn adds: recorded as a gitlink only.
    let inner = fx.top.join("vendor/lib");
    std::fs::create_dir_all(&inner).unwrap();
    git_in(&inner, &["init", "-q", "--template="]);
    std::fs::write(inner.join("x.txt"), "inner\n").unwrap();
    git_in(&inner, &["add", "-A"]);
    git_in(&inner, &["commit", "-q", "-m", "inner"]);
    let id = "sess-sub";
    let (store, _conv) = session(&fx.top, id);
    let t = turn(&store, id, || fx.write("a.txt", "changed\n")).await;
    // A file the target has, now ignored and present: left alone.
    fx.write("b.txt", "keep\n");
    std::fs::write(fx.top.join(".gitignore"), "ignored/\n*.log\nb.txt\n").unwrap();
    fx.git(&["rm", "-q", "--cached", "b.txt"]);
    let preview = store
        .checkpoints()
        .restore_previewed(
            &store,
            None,
            id,
            RestoreRequest {
                turn: Some(t),
                undo: None,
                apply: true,
                preview_tree: None,
            },
        )
        .await
        .unwrap();
    let skipped = preview["skipped"].as_array().unwrap();
    assert!(skipped.iter().any(|s| s["path"] == "b.txt"), "{preview:#}");
    assert_eq!(fx.read("b.txt").unwrap(), "keep\n");
    assert_eq!(
        std::fs::read_to_string(inner.join("x.txt")).unwrap(),
        "inner\n"
    );
    assert!(inner.join(".git").exists());
}

#[tokio::test]
async fn restore_is_refused_while_the_session_works() {
    let fx = Fixture::new();
    let id = "sess-busy";
    let (store, _conv) = session(&fx.top, id);
    let t = turn(&store, id, || fx.write("a.txt", "x\n")).await;
    mode(&store, id, SessionMode::Responding);
    until_working(&store, id).await;
    let refused = store
        .checkpoints()
        .restore_previewed(
            &store,
            None,
            id,
            RestoreRequest {
                turn: Some(t),
                undo: None,
                apply: true,
                preview_tree: None,
            },
        )
        .await;
    assert!(
        matches!(refused, Err(CheckpointError::Conflict(_))),
        "{refused:?}"
    );
    // Still settling after the turn: still refused.
    mode(&store, id, SessionMode::Input);
    let refused = store
        .checkpoints()
        .restore_previewed(
            &store,
            None,
            id,
            RestoreRequest {
                turn: Some(t),
                undo: None,
                apply: false,
                preview_tree: None,
            },
        )
        .await;
    assert!(
        matches!(refused, Err(CheckpointError::Conflict(_))),
        "{refused:?}"
    );
    until_list(&store, id, |l| l["working"] == false).await;
    store
        .checkpoints()
        .restore_previewed(
            &store,
            None,
            id,
            RestoreRequest {
                turn: Some(t),
                undo: None,
                apply: false,
                preview_tree: None,
            },
        )
        .await
        .unwrap();
    // Exactly one of turn / undo.
    assert!(matches!(
        store
            .checkpoints()
            .restore(&store, None, id, RestoreRequest::default())
            .await,
        Err(CheckpointError::BadRequest(_))
    ));
}

/// A snapshot would run the user's filters there, and one of those may name a
/// program of the pull request's own.
#[tokio::test]
async fn a_pull_request_under_review_is_never_snapshotted() {
    let fx = Fixture::new();
    let wt = fx.root.join("wt");
    fx.git(&["worktree", "add", "-q", "-b", "side", wt.to_str().unwrap()]);
    let mark = fx.top.join(".git/worktrees/wt/workspacer-allocation.json");
    for (text, refused) in [
        (r#"{"version":1}"#, false),
        (r#"{"version":1,"review":true}"#, true),
        ("{", true),
    ] {
        std::fs::write(&mark, text).unwrap();
        assert_eq!(Repo::discover(&wt, far()).await.is_err(), refused, "{text}");
    }
}

#[tokio::test]
async fn a_linked_worktree_session_snapshots_and_restores_its_own_tree() {
    let fx = Fixture::new();
    let wt = fx.root.join("wt");
    fx.git(&["worktree", "add", "-q", "-b", "side", wt.to_str().unwrap()]);
    let repo = Repo::discover(&wt.join("."), far()).await.unwrap();
    assert_eq!(repo.top, wt);
    assert!(repo.git_dir.ends_with("worktrees/wt"), "{:?}", repo.git_dir);
    let id = "sess-wt";
    let (store, _conv) = session(&wt, id);
    let t = turn(&store, id, || {
        std::fs::write(wt.join("a.txt"), "worktree edit\n").unwrap()
    })
    .await;
    fx.write("a.txt", "main checkout edit\n");
    store
        .checkpoints()
        .restore_previewed(
            &store,
            None,
            id,
            RestoreRequest {
                turn: Some(t),
                undo: None,
                apply: true,
                preview_tree: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(wt.join("a.txt")).unwrap(),
        "one\ntwo\nthree\n"
    );
    assert_eq!(
        fx.read("a.txt").unwrap(),
        "main checkout edit\n",
        "the main checkout is not the session's"
    );
}

#[tokio::test]
async fn a_checkpoint_from_another_work_tree_is_not_restored_here() {
    let fx = Fixture::new();
    let id = "sess-moved";
    let (store, _conv) = session(&fx.top, id);
    let t = turn(&store, id, || fx.write("a.txt", "x\n")).await;
    // The same repository, seen from a linked worktree: the refs are shared,
    // but the checkpoint names the main checkout.
    let wt = fx.root.join("other");
    fx.git(&["worktree", "add", "-q", "-b", "other", wt.to_str().unwrap()]);
    let (other, _c) = {
        let store = SessionStore::new();
        store.register_managed(id, wt.to_str().unwrap(), Provider::Codex);
        (store, ())
    };
    let refused = other
        .checkpoints()
        .restore_previewed(
            &other,
            None,
            id,
            RestoreRequest {
                turn: Some(t),
                undo: None,
                apply: true,
                preview_tree: None,
            },
        )
        .await;
    assert!(
        matches!(&refused, Err(CheckpointError::Conflict(m)) if m.contains("another work tree")),
        "{refused:?}"
    );
}

#[tokio::test]
async fn a_turn_that_changes_nothing_keeps_no_refs() {
    let fx = Fixture::new();
    let id = "sess-empty";
    let (store, _conv) = session(&fx.top, id);
    mode(&store, id, SessionMode::Responding);
    until_working(&store, id).await;
    assert_eq!(
        fx.refs().len(),
        1,
        "the start snapshot exists while the turn runs"
    );
    mode(&store, id, SessionMode::Input);
    until_list(&store, id, |l| l["working"] == false).await;
    assert!(fx.refs().is_empty(), "{:?}", fx.refs());
}

#[tokio::test]
async fn approval_pauses_and_mode_flapping_stay_one_turn() {
    let fx = Fixture::new();
    let id = "sess-pauses";
    let (store, _conv) = session(&fx.top, id);
    mode(&store, id, SessionMode::Responding);
    until_working(&store, id).await;
    fx.write("a.txt", "first\n");
    mode(&store, id, SessionMode::Approval);
    tokio::time::sleep(Duration::from_millis(400)).await;
    mode(&store, id, SessionMode::Responding);
    mode(&store, id, SessionMode::Question);
    tokio::time::sleep(Duration::from_millis(400)).await;
    mode(&store, id, SessionMode::Responding);
    fx.write("b.txt", "second\n");
    // A flap: back at the prompt for less than the settle window.
    mode(&store, id, SessionMode::Input);
    tokio::time::sleep(Duration::from_millis(40)).await;
    mode(&store, id, SessionMode::Responding);
    fx.write("c.txt", "third\n");
    mode(&store, id, SessionMode::Input);
    let list = until_list(&store, id, |l| {
        !complete_turns(l).is_empty() && l["working"] == false
    })
    .await;
    let turns = complete_turns(&list);
    assert_eq!(turns.len(), 1, "{list:#}");
    assert_eq!(turns[0]["files"], 3);
    assert_eq!(fx.refs().len(), 2);
    // A real second turn after the settle window is its own.
    tokio::time::sleep(Duration::from_millis(300)).await;
    turn(&store, id, || fx.write("d.txt", "fourth\n")).await;
    let list = store.checkpoints().list(&store, None, id).await.unwrap();
    assert_eq!(complete_turns(&list).len(), 2);
}

/// The hub sends a queued message the moment the prompt returns, well inside
/// the settle window: each turn still keeps its own changes and place.
#[tokio::test]
async fn a_queued_message_begins_a_turn_of_its_own() {
    let fx = Fixture::new();
    let id = "sess-queued";
    let (store, conv) = session(&fx.top, id);
    let (tx, _rx) = mpsc::unbounded_channel();
    store.register_managed_prompt(id, tx);
    let stamp = || {
        time::OffsetDateTime::now_utc()
            .format(&time::format_description::well_known::Rfc3339)
            .ok()
    };
    mode(&store, id, SessionMode::Responding);
    until_working(&store, id).await;
    fx.write("first.txt", "first\n");
    // Steering the running turn does not split it.
    store.submit_message(id, "also this".into());
    conv.push(
        id,
        vec![ConversationItem::AssistantText {
            text: "Done".into(),
            message_id: None,
            timestamp: stamp(),
            error: None,
        }],
    );
    mode(&store, id, SessionMode::Input);
    assert_eq!(store.get(id).unwrap().previous_turn_ended_at, None);
    tokio::time::sleep(Duration::from_millis(20)).await;
    store.submit_message(id, "queued".into());
    conv.push(
        id,
        vec![ConversationItem::UserMessage {
            text: "queued".into(),
            uuid: None,
            receipt_uuid: None,
            message_id: None,
            timestamp: stamp(),
        }],
    );
    let ended = store.get(id).unwrap().previous_turn_ended_at.unwrap();
    mode(&store, id, SessionMode::Responding);
    let list = until_list(&store, id, |l| !complete_turns(l).is_empty()).await;
    let first = complete_turns(&list).remove(0);
    assert_eq!(first["files"], 1, "{list:#}");
    assert!(first["anchorAt"].as_i64().unwrap() <= ended, "{first:#}");
    until_working(&store, id).await;
    fx.write("second.txt", "second\n");
    fx.write("third.txt", "third\n");
    mode(&store, id, SessionMode::Input);
    let list = until_list(&store, id, |l| {
        complete_turns(l).len() == 2 && l["working"] == false
    })
    .await;
    let files: Vec<_> = complete_turns(&list)
        .iter()
        .map(|t| t["files"].as_u64().unwrap())
        .collect();
    assert!(files == [1, 2] || files == [2, 1], "{list:#}");
}

#[tokio::test]
async fn the_end_capture_waits_for_the_session_to_go_quiet() {
    let fx = Fixture::new();
    let id = "sess-quiet";
    let (store, _conv) = session(&fx.top, id);
    mode(&store, id, SessionMode::Responding);
    until_working(&store, id).await;
    mode(&store, id, SessionMode::Input);
    // Updates keep arriving (the final message, usage) while the agent's
    // last write lands: the capture waits for them to stop.
    for n in 0..5 {
        tokio::time::sleep(Duration::from_millis(60)).await;
        store.set_thread_name(id, Some(format!("name {n}")));
    }
    fx.write("late.txt", "the last write\n");
    let list = until_list(&store, id, |l| l["working"] == false).await;
    let turns = complete_turns(&list);
    assert_eq!(turns.len(), 1, "{list:#}");
    let diff = store
        .checkpoints()
        .turn_diff(&store, None, id, turns[0]["turn"].as_u64().unwrap())
        .await
        .unwrap();
    assert_eq!(diff["files"][0]["path"], "late.txt");
}

#[tokio::test]
async fn claude_terminal_hooks_make_one_turn_through_a_permission_prompt() {
    use crate::session::HookEvent;
    let fx = Fixture::new();
    let store = SessionStore::new();
    let conv = ConversationStore::new();
    store.checkpoints().set_timing(fast());
    spawn(store.clone(), conv.clone());
    let id = "sess-hooks";
    let cwd = fx.top.to_str().unwrap();
    let hook = |event: &str| HookEvent {
        event: event.into(),
        session_id: id.into(),
        cwd: Some(cwd.into()),
        timestamp: None,
        payload: serde_json::Map::new(),
    };
    store.ingest(hook("SessionStart"));
    store.ingest(hook("UserPromptSubmit"));
    until_working(&store, id).await;
    store.ingest(hook("PreToolUse"));
    fx.write("a.txt", "tool one\n");
    store.ingest(hook("PermissionRequest"));
    tokio::time::sleep(Duration::from_millis(300)).await;
    store.ingest(hook("PostToolUse"));
    fx.write("b.txt", "tool two\n");
    store.ingest(hook("Stop"));
    let list = until_list(&store, id, |l| {
        !complete_turns(l).is_empty() && l["working"] == false
    })
    .await;
    let turns = complete_turns(&list);
    assert_eq!(turns.len(), 1, "{list:#}");
    assert_eq!(turns[0]["files"], 2);
}

#[tokio::test]
async fn pruning_keeps_the_newest_turns_and_forget_drops_everything() {
    let fx = Fixture::new();
    let id = "sess-prune";
    let (store, _conv) = session(&fx.top, id);
    store
        .checkpoints()
        .set_settings_source(Arc::new(|| CheckpointSettings {
            max_per_session: 2,
            ..CheckpointSettings::default()
        }));
    for n in 0..4 {
        turn(&store, id, || fx.write("a.txt", &format!("version {n}\n"))).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let list = store.checkpoints().list(&store, None, id).await.unwrap();
    let turns: Vec<u64> = complete_turns(&list)
        .iter()
        .map(|t| t["turn"].as_u64().unwrap())
        .collect();
    assert_eq!(turns, vec![3, 4]);
    assert_eq!(fx.refs().len(), 4);
    // Restore snapshots are bounded too.
    for _ in 0..(MAX_RESTORE_SNAPSHOTS + 2) {
        store
            .checkpoints()
            .restore_previewed(
                &store,
                None,
                id,
                RestoreRequest {
                    turn: Some(4),
                    undo: None,
                    apply: true,
                    preview_tree: None,
                },
            )
            .await
            .unwrap();
    }
    let list = store.checkpoints().list(&store, None, id).await.unwrap();
    assert_eq!(
        list["restores"].as_array().unwrap().len(),
        MAX_RESTORE_SNAPSHOTS
    );
    // Another session's refs are not this one's.
    let other = "sess-prune-2";
    store.register_managed(other, fx.top.to_str().unwrap(), Provider::Codex);
    turn(&store, other, || fx.write("z.txt", "other\n")).await;
    let pruned = store
        .checkpoints()
        .prune(&store, None, id, true)
        .await
        .unwrap();
    assert_eq!(pruned["deleted"], 4 + MAX_RESTORE_SNAPSHOTS);
    assert!(
        fx.refs().iter().all(|r| r.contains(other)),
        "{:?}",
        fx.refs()
    );
    assert_eq!(fx.refs().len(), 2);
}

#[tokio::test]
async fn disabled_checkpoints_capture_nothing() {
    let fx = Fixture::new();
    let id = "sess-off";
    let (store, _conv) = session(&fx.top, id);
    store
        .checkpoints()
        .set_settings_source(Arc::new(|| CheckpointSettings {
            enabled: false,
            ..CheckpointSettings::default()
        }));
    mode(&store, id, SessionMode::Responding);
    fx.write("a.txt", "x\n");
    mode(&store, id, SessionMode::Input);
    let list = until_list(&store, id, |l| l["working"] == false).await;
    assert_eq!(list["enabled"], false);
    assert!(fx.refs().is_empty());
}

#[tokio::test]
async fn fetch_prune_and_gc_keep_checkpoint_refs_and_push_never_sends_them() {
    let fx = Fixture::new();
    let remote = fx.root.join("remote.git");
    git_in(
        &fx.root,
        &[
            "init",
            "-q",
            "--bare",
            "--template=",
            remote.to_str().unwrap(),
        ],
    );
    fx.git(&["remote", "add", "origin", remote.to_str().unwrap()]);
    fx.git(&["push", "-q", "-u", "origin", "main"]);
    let id = "sess-gc";
    let (store, _conv) = session(&fx.top, id);
    let t = turn(&store, id, || fx.write("a.txt", "kept\n")).await;
    let refs = fx.refs();
    assert_eq!(refs.len(), 2);
    fx.git(&["fetch", "-q", "--prune", "origin"]);
    fx.git(&["gc", "-q", "--prune=now"]);
    assert_eq!(fx.refs(), refs, "refs survive fetch --prune and gc");
    assert!(std::fs::read_to_string(fx.top.join(".git/packed-refs"))
        .unwrap()
        .contains("refs/workspacer/checkpoints"));
    store
        .checkpoints()
        .turn_diff(&store, None, id, t)
        .await
        .unwrap();
    fx.write("b.txt", "pushed\n");
    fx.git(&["commit", "-q", "-am", "more"]);
    fx.git(&["push", "-q"]);
    let remote_refs = git_in(&remote, &["for-each-ref", "--format=%(refname)"]);
    assert!(!remote_refs.contains("workspacer"), "{remote_refs}");
}

/// A restore request for `turn` or `undo`.
pub(super) fn ask(turn: Option<u64>, undo: Option<&Value>, apply: bool) -> RestoreRequest {
    RestoreRequest {
        turn,
        undo: undo.and_then(Value::as_str).map(str::to_owned),
        apply,
        preview_tree: None,
    }
}

pub(super) fn names(value: &Value) -> Vec<String> {
    let mut out: Vec<String> = value
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect();
    out.sort();
    out
}

#[tokio::test]
async fn a_file_ignored_before_the_turn_is_never_deleted_or_shown_as_added() {
    let fx = Fixture::new();
    let id = "sess-unignored";
    let (store, _conv) = session(&fx.top, id);
    // There before the turn, ignored by `*.log`.
    fx.write("secret.log", "the user's secret\n");
    fx.write("cache/blob.log", "an ignored folder's file\n");
    let t = turn(&store, id, || {
        // The turn stops ignoring `*.log`, then writes a log of its own.
        fx.write(".gitignore", "ignored/\n");
        fx.write("made.log", "the agent's log\n");
        fx.write("c.txt", "agent\n");
    })
    .await;
    let diff = store
        .checkpoints()
        .turn_diff(&store, None, id, t)
        .await
        .unwrap();
    let files: Vec<&str> = diff["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    assert_eq!(files, [".gitignore", "c.txt", "made.log"], "{diff:#}");
    assert!(!diff["patch"].as_str().unwrap().contains("secret"));

    let preview = store
        .checkpoints()
        .restore(&store, None, id, ask(Some(t), None, false))
        .await
        .unwrap();
    assert_eq!(
        names(&preview["delete"]),
        ["c.txt", "made.log"],
        "{preview:#}"
    );
    let skipped: Vec<(&str, &str)> = preview["skipped"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| (s["path"].as_str().unwrap(), s["reason"].as_str().unwrap()))
        .collect();
    assert!(
        skipped.contains(&("secret.log", super::IGNORED_BEFORE))
            && skipped.contains(&("cache/blob.log", super::IGNORED_BEFORE)),
        "{preview:#}"
    );
    let applied = store
        .checkpoints()
        .restore_previewed(&store, None, id, ask(Some(t), None, true))
        .await
        .unwrap();
    assert_eq!(fx.read("secret.log").unwrap(), "the user's secret\n");
    assert_eq!(
        fx.read("cache/blob.log").unwrap(),
        "an ignored folder's file\n"
    );
    assert!(fx.read("made.log").is_none() && fx.read("c.txt").is_none());
    assert_eq!(fx.read(".gitignore").unwrap(), "ignored/\n*.log\n");

    // Undo puts the turn's files back and leaves the ignored ones alone.
    store
        .checkpoints()
        .restore_previewed(&store, None, id, ask(None, Some(&applied["undo"]), true))
        .await
        .unwrap();
    assert_eq!(fx.read("made.log").unwrap(), "the agent's log\n");
    assert_eq!(fx.read("secret.log").unwrap(), "the user's secret\n");
}

#[tokio::test]
async fn applying_acts_only_on_what_was_previewed() {
    let fx = Fixture::new();
    let id = "sess-preview";
    let (store, _conv) = session(&fx.top, id);
    let t = turn(&store, id, || fx.write("a.txt", "agent\n")).await;
    let preview = store
        .checkpoints()
        .restore(&store, None, id, ask(Some(t), None, false))
        .await
        .unwrap();
    let tree = preview["previewTree"].as_str().unwrap().to_owned();
    assert!(git::is_hash(&tree), "{preview:#}");
    let missing = store
        .checkpoints()
        .restore(&store, None, id, ask(Some(t), None, true))
        .await;
    assert!(
        matches!(missing, Err(CheckpointError::BadRequest(_))),
        "{missing:?}"
    );
    // Someone writes after the preview: the confirm is refused, nothing moves.
    fx.write("late.txt", "written after the preview\n");
    let stale = store
        .checkpoints()
        .restore(
            &store,
            None,
            id,
            RestoreRequest {
                preview_tree: Some(tree.clone()),
                ..ask(Some(t), None, true)
            },
        )
        .await;
    assert!(
        matches!(&stale, Err(CheckpointError::Conflict(m)) if m.contains("since the preview")),
        "{stale:?}"
    );
    assert_eq!(fx.read("a.txt").unwrap(), "agent\n");
    assert_eq!(fx.read("late.txt").unwrap(), "written after the preview\n");
    let list = store.checkpoints().list(&store, None, id).await.unwrap();
    assert!(list["restores"].as_array().unwrap().is_empty(), "{list:#}");
}

#[cfg(unix)]
#[tokio::test]
async fn no_git_hook_runs_during_capture_or_restore() {
    use std::os::unix::fs::PermissionsExt;
    let fx = Fixture::new();
    let hooks = fx.root.join("hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    for hook in [
        "reference-transaction",
        "post-index-change",
        "post-checkout",
    ] {
        let marker = fx.root.join(format!("ran-{hook}"));
        let script = hooks.join(hook);
        std::fs::write(
            &script,
            format!("#!/bin/sh\ntouch '{}'\n", marker.display()),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    fx.git(&["config", "core.hooksPath", hooks.to_str().unwrap()]);
    // The hooks work for plain git.
    fx.git(&["update-ref", "refs/probe", "HEAD"]);
    let marker = fx.root.join("ran-reference-transaction");
    assert!(marker.exists(), "the test hook runs for plain git");
    std::fs::remove_file(&marker).unwrap();
    fx.git(&["update-ref", "-d", "refs/probe"]);
    std::fs::remove_file(&marker).unwrap();
    let _ = std::fs::remove_file(fx.root.join("ran-post-index-change"));

    let id = "sess-hooks";
    let (store, _conv) = session(&fx.top, id);
    let t = turn(&store, id, || fx.write("a.txt", "agent\n")).await;
    let applied = store
        .checkpoints()
        .restore_previewed(&store, None, id, ask(Some(t), None, true))
        .await
        .unwrap();
    assert_eq!(applied["applied"], true);
    store
        .checkpoints()
        .prune(&store, None, id, true)
        .await
        .unwrap();
    for hook in [
        "reference-transaction",
        "post-index-change",
        "post-checkout",
    ] {
        assert!(
            !fx.root.join(format!("ran-{hook}")).exists(),
            "{hook} ran during a checkpoint command"
        );
    }
}

#[tokio::test]
async fn a_folder_of_the_turns_files_goes_back_to_the_file_it_was() {
    let fx = Fixture::new();
    let id = "sess-dir-file";
    let (store, _conv) = session(&fx.top, id);
    fx.write("x", "x was a file\n");
    fx.write("w", "w was a file too\n");
    let t = turn(&store, id, || {
        std::fs::remove_file(fx.top.join("x")).unwrap();
        fx.write("x/y.txt", "now a folder\n");
        std::fs::remove_file(fx.top.join("w")).unwrap();
        fx.write("w/z.txt", "a folder too\n");
    })
    .await;
    // The user drops an ignored file into one of them: that one stays.
    fx.write("w/keep.log", "ignored, the user's\n");
    let preview = store
        .checkpoints()
        .restore(&store, None, id, ask(Some(t), None, false))
        .await
        .unwrap();
    assert_eq!(names(&preview["delete"]), ["w/z.txt", "x/y.txt"]);
    assert_eq!(names(&preview["recreate"]), ["x"], "{preview:#}");
    assert_eq!(
        preview["skipped"],
        serde_json::json!([{"path": "w", "reason": super::FOLDER_IN_THE_WAY}])
    );
    let applied = store
        .checkpoints()
        .restore_previewed(&store, None, id, ask(Some(t), None, true))
        .await
        .unwrap();
    assert_eq!(fx.read("x").unwrap(), "x was a file\n");
    assert_eq!(fx.read("w/keep.log").unwrap(), "ignored, the user's\n");
    assert!(fx.read("w/z.txt").is_none());
    store
        .checkpoints()
        .restore_previewed(&store, None, id, ask(None, Some(&applied["undo"]), true))
        .await
        .unwrap();
    assert_eq!(fx.read("x/y.txt").unwrap(), "now a folder\n");
}

/// Whether the fixture's file system ignores letter case.
fn case_insensitive(fx: &Fixture) -> bool {
    fx.write("CaseProbe", "");
    let folded = fx.top.join("caseprobe").exists();
    std::fs::remove_file(fx.top.join("CaseProbe")).unwrap();
    folded
}

#[tokio::test]
async fn a_case_only_rename_is_restored_without_losing_the_file() {
    let fx = Fixture::new();
    let id = "sess-case";
    let (store, _conv) = session(&fx.top, id);
    fx.write("README.md", "read me\n");
    let t = turn(&store, id, || {
        std::fs::rename(fx.top.join("README.md"), fx.top.join("readme.md")).unwrap();
        fx.write("readme.md", "read me, edited\n");
    })
    .await;
    let preview = store
        .checkpoints()
        .restore(&store, None, id, ask(Some(t), None, false))
        .await
        .unwrap();
    assert_eq!(names(&preview["delete"]), ["readme.md"], "{preview:#}");
    assert_eq!(names(&preview["recreate"]), ["README.md"], "{preview:#}");
    store
        .checkpoints()
        .restore_previewed(&store, None, id, ask(Some(t), None, true))
        .await
        .unwrap();
    assert_eq!(fx.read("README.md").unwrap(), "read me\n");
    if !case_insensitive(&fx) {
        assert!(fx.read("readme.md").is_none());
    }
}

#[test]
fn names_are_matched_on_disk_by_case_when_not_exactly() {
    let dir = tempfile::tempdir().unwrap();
    let top = dir.path();
    std::fs::create_dir_all(top.join("Docs")).unwrap();
    std::fs::write(top.join("Docs/ReadMe.md"), "x").unwrap();
    assert_eq!(
        super::spelled_on_disk(top, b"docs/README.md").as_deref(),
        Some(&b"Docs/ReadMe.md"[..])
    );
    assert_eq!(
        super::spelled_on_disk(top, b"Docs/ReadMe.md").as_deref(),
        Some(&b"Docs/ReadMe.md"[..])
    );
    assert_eq!(super::spelled_on_disk(top, b"Docs/other.md"), None);
    let deleting: HashSet<&[u8]> = [&b"Docs/ReadMe.md"[..]].into_iter().collect();
    assert!(super::clears(top, b"Docs", &deleting));
    assert!(super::clears(top, b"Docs/ReadMe.md", &deleting));
    std::fs::write(top.join("Docs/kept.txt"), "y").unwrap();
    assert!(!super::clears(top, b"Docs", &deleting));
}

#[tokio::test]
async fn emptied_folders_go_but_ones_already_empty_stay() {
    let fx = Fixture::new();
    let id = "sess-empty";
    let (store, _conv) = session(&fx.top, id);
    std::fs::create_dir_all(fx.top.join("logs-dir/inner")).unwrap();
    std::fs::create_dir_all(fx.top.join("spare")).unwrap();
    let t = turn(&store, id, || {
        fx.write("logs-dir/inner/a.txt", "agent\n");
        fx.write("spare/b.txt", "agent\n");
        fx.write("fresh/deep/c.txt", "agent\n");
    })
    .await;
    store
        .checkpoints()
        .restore_previewed(&store, None, id, ask(Some(t), None, true))
        .await
        .unwrap();
    assert!(
        fx.top.join("logs-dir/inner").is_dir(),
        "already empty: kept"
    );
    assert!(fx.top.join("spare").is_dir(), "already empty: kept");
    assert!(!fx.top.join("fresh").exists(), "the turn's folders go");
    assert!(fx.read("spare/b.txt").is_none());
}

#[tokio::test]
async fn an_untracked_repository_without_commits_does_not_stop_captures() {
    let fx = Fixture::new();
    let scratch = fx.top.join("scratch");
    std::fs::create_dir_all(&scratch).unwrap();
    git_in(&scratch, &["init", "-q", "--template="]);
    std::fs::write(scratch.join("notes.txt"), "not committed\n").unwrap();
    let repo = Repo::discover(&fx.top, far()).await.unwrap();
    let tree = repo
        .snapshot_tree(&roomy(), 0, Duration::ZERO, Capture::default())
        .await
        .unwrap()
        .tree;
    assert!(
        !tree_paths(&fx, &tree)
            .iter()
            .any(|p| p.starts_with("scratch")),
        "left out"
    );
    let id = "sess-nested-empty";
    let (store, _conv) = session(&fx.top, id);
    let t = turn(&store, id, || fx.write("a.txt", "agent\n")).await;
    let list = store.checkpoints().list(&store, None, id).await.unwrap();
    assert_eq!(list["stalled"], Value::Null);
    let diff = store
        .checkpoints()
        .turn_diff(&store, None, id, t)
        .await
        .unwrap();
    assert_eq!(diff["files"][0]["path"], "a.txt");
}

#[tokio::test]
async fn captures_skipped_in_a_row_are_reported_until_one_works() {
    let fx = Fixture::new();
    let id = "sess-stalled";
    let (store, _conv) = session(&fx.top, id);
    let merge = fx.top.join(".git/MERGE_HEAD");
    std::fs::write(&merge, "0000000000000000000000000000000000000000\n").unwrap();
    let skips = |list: &Value| list["skipped"].as_array().map_or(0, Vec::len);
    for n in 1..=super::STALLED_AFTER as usize {
        mode(&store, id, SessionMode::Responding);
        until_list(&store, id, |l| skips(l) == n).await;
        mode(&store, id, SessionMode::Input);
        until_list(&store, id, |l| l["working"] == false).await;
    }
    let list = store.checkpoints().list(&store, None, id).await.unwrap();
    assert_eq!(list["stalled"]["count"], super::STALLED_AFTER, "{list:#}");
    assert!(list["stalled"]["reason"]
        .as_str()
        .unwrap()
        .contains("merge"));
    std::fs::remove_file(&merge).unwrap();
    // The next start capture works: no longer stalled.
    mode(&store, id, SessionMode::Responding);
    until_list(&store, id, |l| l["stalled"].is_null()).await;
    fx.write("a.txt", "agent\n");
    mode(&store, id, SessionMode::Input);
    until_list(&store, id, |l| complete_turns(l).len() == 1).await;
}

#[tokio::test]
async fn stale_temporary_indexes_are_swept_and_pruned_sessions_drop_their_slot() {
    let fx = Fixture::new();
    let git_dir = fx.top.join(".git");
    let old = git_dir.join("workspacer-checkpoint-1-old.index");
    let fresh = git_dir.join("workspacer-checkpoint-1-fresh.index");
    std::fs::write(&old, "x").unwrap();
    std::fs::write(&fresh, "x").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&old)
        .unwrap()
        .set_modified(std::time::SystemTime::now() - Duration::from_secs(3600))
        .unwrap();
    Repo::discover(&fx.top, far()).await.unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while old.exists() {
        assert!(std::time::Instant::now() < deadline, "stale index kept");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        fresh.exists(),
        "a recent one may belong to a running capture"
    );

    let store = SessionStore::new();
    let checkpoints = store.checkpoints();
    checkpoints
        .prune_at(&store, &fx.top, "gone-session", true)
        .await
        .unwrap();
    assert!(!checkpoints.inner.slots.contains_key("gone-session"));
}

#[tokio::test]
async fn a_same_size_edit_as_new_as_the_index_is_still_seen() {
    let fx = Fixture::new();
    // Only size and whole-second mtime compared: the edit below is visible
    // to git solely because the entry is as new as the index (racy).
    fx.git(&["config", "core.checkStat", "minimal"]);
    fx.git(&["config", "core.trustctime", "false"]);
    let then = std::time::SystemTime::now() - Duration::from_secs(120);
    let touch = |path: &Path| {
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(then)
            .unwrap();
    };
    fx.write("a.txt", "aaaa\n");
    touch(&fx.top.join("a.txt"));
    fx.git(&["add", "a.txt"]);
    touch(&fx.top.join(".git/index"));
    fx.write("a.txt", "bbbb\n");
    touch(&fx.top.join("a.txt"));
    let repo = Repo::discover(&fx.top, far()).await.unwrap();
    let tree = repo
        .snapshot_tree(&roomy(), 0, Duration::ZERO, Capture::default())
        .await
        .unwrap()
        .tree;
    assert_eq!(
        fx.git(&["cat-file", "-p", &format!("{tree}:a.txt")]),
        "bbbb"
    );
}

/// `count` ignored object files scattered over `count / 10` folders, as an
/// in-tree build leaves them.
fn scatter_objects(fx: &Fixture, count: usize) {
    for n in 0..count {
        fx.write(
            &format!("src/part-{}/unit-{n}.o", n / 10),
            &format!("object {n}\n"),
        );
    }
}

/// A file budget of `max_files` for every capture in `store`.
fn file_budget(store: &SessionStore, max_files: u64) {
    store
        .checkpoints()
        .set_settings_source(Arc::new(move || CheckpointSettings {
            max_files,
            ..CheckpointSettings::default()
        }));
}

/// The record of the snapshot `name` (a ref) points at.
async fn record_of(fx: &Fixture, name: &str) -> Result<Untracked, Skip> {
    let repo = Repo::discover(&fx.top, far()).await.unwrap();
    let records = repo.refs(name, true, far()).await.unwrap();
    assert_eq!(records.len(), 1);
    repo.untracked(&records[0], far()).await
}

fn start_ref(fx: &Fixture, turn: u64) -> String {
    fx.refs()
        .into_iter()
        .find(|r| r.ends_with(&format!("/{turn}/start")))
        .expect("a start ref")
}

pub(super) fn skipped_reasons(preview: &Value) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = preview["skipped"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            (
                s["path"].as_str().unwrap().to_owned(),
                s["reason"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    out.sort();
    out
}

#[tokio::test]
async fn scattered_ignored_files_over_the_file_budget_still_capture() {
    let fx = Fixture::new();
    fx.write(".gitignore", "ignored/\n*.log\n*.o\n");
    fx.git(&["commit", "-q", "-am", "ignore objects"]);
    scatter_objects(&fx, 150);
    let id = "sess-overflow";
    let (store, _conv) = session(&fx.top, id);
    file_budget(&store, 100);
    let t = turn(&store, id, || fx.write("c.txt", "agent\n")).await;
    let list = store.checkpoints().list(&store, None, id).await.unwrap();
    assert!(list["stalled"].is_null(), "{list:#}");
    assert_eq!(
        list["skipped"].as_array().map_or(0, Vec::len),
        0,
        "{list:#}"
    );
    // The start snapshot says its record overflowed rather than list a part.
    let record = record_of(&fx, &start_ref(&fx, t)).await.unwrap();
    assert!(record.overflow(), "{record:?}");
    assert!(!record.was_ignored(b"src/part-0/unit-0.o"));
    let diff = store
        .checkpoints()
        .turn_diff(&store, None, id, t)
        .await
        .unwrap();
    let files: Vec<&str> = diff["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    assert_eq!(files, ["c.txt"], "{diff:#}");
}

#[tokio::test]
async fn a_restore_to_an_overflowed_snapshot_never_deletes_an_ignored_file() {
    let fx = Fixture::new();
    fx.write(".gitignore", "ignored/\n*.log\n*.o\n");
    fx.git(&["commit", "-q", "-am", "ignore objects"]);
    scatter_objects(&fx, 150);
    // There before the turn, ignored by `*.log`.
    fx.write("secret.log", "the user's secret\n");
    fx.write("deep/er/trace.log", "an ignored file in a folder\n");
    let id = "sess-overflow-restore";
    let (store, _conv) = session(&fx.top, id);
    file_budget(&store, 100);
    let t = turn(&store, id, || {
        // The turn stops ignoring `*.log`, then writes a file of its own.
        fx.write(".gitignore", "ignored/\n*.o\n");
        fx.write("c.txt", "agent\n");
    })
    .await;
    assert!(record_of(&fx, &start_ref(&fx, t)).await.unwrap().overflow());
    // The start's own rules still say the logs were ignored then: the
    // turn's diff does not claim them.
    let diff = store
        .checkpoints()
        .turn_diff(&store, None, id, t)
        .await
        .unwrap();
    let files: Vec<&str> = diff["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    assert_eq!(files, [".gitignore", "c.txt"], "{diff:#}");

    let preview = store
        .checkpoints()
        .restore(&store, None, id, ask(Some(t), None, false))
        .await
        .unwrap();
    assert_eq!(names(&preview["delete"]), ["c.txt"], "{preview:#}");
    assert_eq!(
        skipped_reasons(&preview),
        [
            (
                "deep/er/trace.log".into(),
                super::IGNORED_BY_ITS_RULES.into()
            ),
            ("secret.log".into(), super::IGNORED_BY_ITS_RULES.into()),
        ],
        "{preview:#}"
    );
    store
        .checkpoints()
        .restore_previewed(&store, None, id, ask(Some(t), None, true))
        .await
        .unwrap();
    assert_eq!(fx.read("secret.log").unwrap(), "the user's secret\n");
    assert_eq!(
        fx.read("deep/er/trace.log").unwrap(),
        "an ignored file in a folder\n"
    );
    assert_eq!(fx.read("src/part-14/unit-149.o").unwrap(), "object 149\n");
    assert!(fx.read("c.txt").is_none());
    assert_eq!(fx.read(".gitignore").unwrap(), "ignored/\n*.log\n*.o\n");
}

#[tokio::test]
async fn the_rules_in_force_at_capture_decide_what_was_ignored() {
    let fx = Fixture::new();
    // Ignored at capture by the tree's .gitignore files, by info/exclude,
    // by core.excludesFile, and by an ignored .gitignore the tree never holds.
    fx.write(".gitignore", "*.log\nbuild/\nhidden/.gitignore\n");
    fx.write("sub/.gitignore", "*.o\n!keep.o\n");
    fx.write("hidden/.gitignore", "z.txt\n");
    std::fs::create_dir_all(fx.top.join(".git/info")).unwrap();
    std::fs::write(fx.top.join(".git/info/exclude"), "local-only\n").unwrap();
    let mine = fx.root.join("my-excludes");
    std::fs::write(&mine, "mine.txt\n").unwrap();
    fx.git(&["config", "core.excludesFile", mine.to_str().unwrap()]);
    for n in 0..10 {
        fx.write(&format!("{n}.log"), "log\n");
    }
    let repo = Repo::discover(&fx.top, far()).await.unwrap();
    let snapshot = repo
        .snapshot_tree(
            &Budget {
                max_files: 5,
                ..roomy()
            },
            0,
            Duration::ZERO,
            Capture {
                record: true,
                forget: None,
            },
        )
        .await
        .unwrap();
    assert!(snapshot.untracked.overflow(), "{:?}", snapshot.untracked);
    let rules = snapshot.untracked.rules();
    assert!(rules.is_some(), "{:?}", snapshot.untracked);
    // Every rule in the work tree and git dir changes or goes: the ones in
    // force at capture still decide.
    fx.write(".gitignore", "");
    std::fs::remove_file(fx.top.join("sub/.gitignore")).unwrap();
    std::fs::remove_file(fx.top.join("hidden/.gitignore")).unwrap();
    std::fs::write(fx.top.join(".git/info/exclude"), "").unwrap();
    std::fs::write(&mine, "").unwrap();
    let asked: Vec<Vec<u8>> = [
        "a.log",
        "deep/er/q.log",
        "build/x/y.c",
        "sub/x.o",
        "sub/keep.o",
        "local-only",
        "mine.txt",
        "hidden/z.txt",
        "plain.txt",
        ":(glob)*.txt",
        ":(top)odd.log",
    ]
    .iter()
    .map(|p| p.as_bytes().to_vec())
    .collect();
    let ignored = repo
        .ignored_by(&snapshot.tree, rules, &asked, far())
        .await
        .unwrap();
    let mut ignored: Vec<String> = ignored.iter().map(|p| git::lossy(p)).collect();
    ignored.sort();
    assert_eq!(
        ignored,
        [
            ":(top)odd.log",
            "a.log",
            "build/x/y.c",
            "deep/er/q.log",
            "hidden/z.txt",
            "local-only",
            "mine.txt",
            "sub/x.o"
        ]
    );
    // No rules kept: an error, never "nothing was ignored".
    assert!(repo
        .ignored_by(&snapshot.tree, None, &asked, far())
        .await
        .is_err());
    assert!(repo
        .ignored_by(&snapshot.tree, rules, &[], far())
        .await
        .unwrap()
        .is_empty());
    // Nothing is left behind in the temporary folder.
    let left = std::fs::read_dir(std::env::temp_dir())
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| {
            e.file_name().to_string_lossy().starts_with(&format!(
                "workspacer-checkpoint-rules-{}-",
                std::process::id()
            ))
        })
        .count();
    assert_eq!(left, 0);
}

#[test]
fn a_record_that_cannot_be_read_in_full_is_an_error_not_an_empty_one() {
    let meta = "Workspacer turn checkpoint (s 1 start)\n\n{\"session\":\"s\"}\n";
    // From an old commit's message, and from a record of its own: the same.
    let read = |json: &str| {
        let own = Untracked::from_json(json);
        let old = Untracked::from_message(format!("{meta}untracked {json}\n").as_bytes());
        assert_eq!(own, old, "{json}");
        own
    };
    // No record (a snapshot taken without one): empty.
    assert_eq!(
        Untracked::from_message(meta.as_bytes()).unwrap(),
        Untracked::default()
    );
    let good = Untracked::new(vec![b"secret.log".to_vec(), vec![0xff, b'x']], vec![]);
    assert_eq!(read(&good.to_json()).unwrap(), good);
    // Overflowed, with no rules kept and with rules kept.
    let bare = read(&Untracked::overflowed(None).to_json()).unwrap();
    assert!(bare.overflow() && bare.rules().is_none());
    let kept = read(concat!(
        "{\"overflow\":true,\"rules\":{\"exclude\":\"private.txt\\n\",",
        "\"excludesFile\":{\"hex\":\"ff0a\"},",
        "\"gitignores\":[[\"sub/.gitignore\",\"secret.txt\\n\"]]}}"
    ))
    .unwrap();
    assert!(kept.overflow() && kept.rules().is_some());
    assert_eq!(read(&kept.to_json()).unwrap(), kept);
    for bad in [
        "{\"ignored\":[\"secret.log\"",
        "{\"ignored\":[{\"hex\":\"zz\"}]}",
        "{\"ignored\":[{\"hex\":\"abc\"}]}",
        "[1,2]",
        "{\"overflow\":true,\"rules\":{\"exclude\":{\"hex\":\"z\"},\"excludesFile\":\"\"}}",
        "{\"overflow\":true,\"rules\":{\"exclude\":\"\"}}",
    ] {
        assert!(read(bad).is_err(), "{bad}");
    }
}

#[tokio::test]
async fn a_restore_to_a_snapshot_with_an_unreadable_record_is_refused() {
    let fx = Fixture::new();
    fx.write("secret.log", "the user's secret\n");
    let id = "sess-bad-record";
    let (store, _conv) = session(&fx.top, id);
    let t = turn(&store, id, || {
        fx.write(".gitignore", "ignored/\n");
        fx.write("c.txt", "agent\n");
    })
    .await;
    // Cut the start snapshot's record short, as a capped read would.
    let name = start_ref(&fx, t);
    let whole = fx.git(&["cat-file", "blob", &format!("{name}:untracked")]);
    let cut = fx.root.join("cut");
    std::fs::write(&cut, &whole[..whole.len() / 2]).unwrap();
    let blob = fx.git(&["hash-object", "-w", cut.to_str().unwrap()]);
    let entries: String = fx
        .git(&["ls-tree", &name])
        .lines()
        .map(|entry| match entry.ends_with("\tuntracked") {
            true => format!("100644 blob {blob}\tuntracked\n"),
            false => format!("{entry}\n"),
        })
        .collect();
    let broken = git_fed(&fx.top, &["mktree"], &entries);
    fx.git(&["update-ref", &name, &broken]);
    let err = store
        .checkpoints()
        .restore(&store, None, id, ask(Some(t), None, false))
        .await
        .unwrap_err();
    assert!(
        format!("{err:?}").contains("cannot restore to this snapshot"),
        "{err:?}"
    );
    // The same in the old format.
    let commit = to_commit(&fx, &name);
    let message = fx.git(&["log", "-1", "--format=%B", &commit]);
    assert!(message.contains("\nuntracked "), "{message}");
    let err = store
        .checkpoints()
        .restore(&store, None, id, ask(Some(t), None, false))
        .await
        .unwrap_err();
    assert!(
        format!("{err:?}").contains("cannot restore to this snapshot"),
        "{err:?}"
    );
    assert_eq!(fx.read("secret.log").unwrap(), "the user's secret\n");
    assert_eq!(fx.read("c.txt").unwrap(), "agent\n");
}

/// A repository whose ignored files overflow a 100-file record: 150 object
/// files under a committed `*.o` rule, with the session's budget set.
pub(super) fn overflowing(gitignore: &str, id: &str) -> (Fixture, SessionStore, ConversationStore) {
    let fx = Fixture::new();
    fx.write(".gitignore", gitignore);
    fx.git(&["commit", "-q", "-am", "ignore objects"]);
    scatter_objects(&fx, 150);
    let (store, conv) = session(&fx.top, id);
    file_budget(&store, 100);
    (fx, store, conv)
}

#[tokio::test]
async fn a_restore_keeps_files_that_excludes_emptied_since_had_ignored() {
    let (fx, store, _conv) = overflowing("ignored/\n*.log\n*.o\n", "sess-excludes");
    let id = "sess-excludes";
    std::fs::create_dir_all(fx.top.join(".git/info")).unwrap();
    std::fs::write(fx.top.join(".git/info/exclude"), "private.txt\n").unwrap();
    let mine = fx.root.join("my-excludes");
    std::fs::write(&mine, "mine.txt\n").unwrap();
    fx.git(&["config", "core.excludesFile", mine.to_str().unwrap()]);
    fx.write("private.txt", "private\n");
    fx.write("mine.txt", "mine\n");
    let t = turn(&store, id, || fx.write("c.txt", "agent\n")).await;
    assert!(record_of(&fx, &start_ref(&fx, t)).await.unwrap().overflow());
    // The user empties both excludes files after the turn.
    std::fs::write(fx.top.join(".git/info/exclude"), "").unwrap();
    std::fs::write(&mine, "").unwrap();
    let preview = store
        .checkpoints()
        .restore(&store, None, id, ask(Some(t), None, false))
        .await
        .unwrap();
    assert_eq!(names(&preview["delete"]), ["c.txt"], "{preview:#}");
    assert_eq!(
        skipped_reasons(&preview),
        [
            ("mine.txt".into(), super::IGNORED_BY_ITS_RULES.into()),
            ("private.txt".into(), super::IGNORED_BY_ITS_RULES.into()),
        ],
        "{preview:#}"
    );
    store
        .checkpoints()
        .restore_previewed(&store, None, id, ask(Some(t), None, true))
        .await
        .unwrap();
    assert_eq!(fx.read("private.txt").unwrap(), "private\n");
    assert_eq!(fx.read("mine.txt").unwrap(), "mine\n");
    assert!(fx.read("c.txt").is_none());
}

#[tokio::test]
async fn a_restore_keeps_files_an_ignored_gitignore_had_ignored() {
    let (fx, store, _conv) = overflowing(
        "ignored/\n*.log\n*.o\nsub/.gitignore\n",
        "sess-ignored-gitignore",
    );
    let id = "sess-ignored-gitignore";
    // A .gitignore that is itself ignored, so no snapshot tree holds it.
    fx.write("sub/.gitignore", "secret.txt\n");
    fx.write("sub/secret.txt", "secret\n");
    let t = turn(&store, id, || fx.write("c.txt", "agent\n")).await;
    std::fs::remove_file(fx.top.join("sub/.gitignore")).unwrap();
    let preview = store
        .checkpoints()
        .restore(&store, None, id, ask(Some(t), None, false))
        .await
        .unwrap();
    assert_eq!(names(&preview["delete"]), ["c.txt"], "{preview:#}");
    assert_eq!(
        skipped_reasons(&preview),
        [("sub/secret.txt".into(), super::IGNORED_BY_ITS_RULES.into())],
        "{preview:#}"
    );
    store
        .checkpoints()
        .restore_previewed(&store, None, id, ask(Some(t), None, true))
        .await
        .unwrap();
    assert_eq!(fx.read("sub/secret.txt").unwrap(), "secret\n");
    assert!(fx.read("c.txt").is_none());
}

#[tokio::test]
async fn unreadable_rules_hold_every_deletion_and_a_confirm_must_match_its_preview() {
    let (fx, store, _conv) = overflowing("ignored/\n*.log\n*.o\n", "sess-unreadable");
    let id = "sess-unreadable";
    let t = turn(&store, id, || {
        fx.write(".gitignore", "ignored/\n*.log\n*.o\n# edited\n");
        fx.write("c.txt", "agent\n");
    })
    .await;
    // The target's .gitignore can no longer be read.
    let start = fx.git(&["rev-parse", &start_ref(&fx, t)]);
    let blob = fx.git(&["rev-parse", &format!("{start}:snapshot/.gitignore")]);
    let loose = fx
        .top
        .join(".git/objects")
        .join(&blob[..2])
        .join(&blob[2..]);
    let aside = fx.root.join("blob-aside");
    std::fs::rename(&loose, &aside).unwrap();
    let preview = store
        .checkpoints()
        .restore(&store, None, id, ask(Some(t), None, false))
        .await
        .unwrap();
    assert!(names(&preview["delete"]).is_empty(), "{preview:#}");
    assert_eq!(
        skipped_reasons(&preview),
        [("c.txt".into(), super::IGNORE_UNCHECKED.into())],
        "{preview:#}"
    );
    // The rules can be read again before the confirm: applying now would
    // delete what the preview said it would keep, so it is refused.
    std::fs::rename(&aside, &loose).unwrap();
    let token = preview["previewTree"].as_str().unwrap().to_owned();
    let stale = store
        .checkpoints()
        .restore(
            &store,
            None,
            id,
            RestoreRequest {
                preview_tree: Some(token),
                ..ask(Some(t), None, true)
            },
        )
        .await;
    assert!(
        matches!(&stale, Err(CheckpointError::Conflict(m)) if m.contains("since the preview")),
        "{stale:?}"
    );
    assert_eq!(fx.read("c.txt").unwrap(), "agent\n");
    // A fresh preview shows the delete, and its confirm goes through.
    store
        .checkpoints()
        .restore_previewed(&store, None, id, ask(Some(t), None, true))
        .await
        .unwrap();
    assert!(fx.read("c.txt").is_none());
    assert_eq!(fx.read(".gitignore").unwrap(), "ignored/\n*.log\n*.o\n");
}

/// `add -A` is skipped when nothing differs from the index. What a turn
/// already staged, and a submodule it only moved to another commit, must
/// still be in its snapshot.
#[tokio::test]
async fn staged_work_and_a_moved_submodule_alone_are_still_recorded() {
    let fx = Fixture::new();
    let inner = fx.top.join("vendor/lib");
    std::fs::create_dir_all(&inner).unwrap();
    git_in(&inner, &["init", "-q", "--template="]);
    git_in(&inner, &["commit", "-q", "--allow-empty", "-m", "one"]);
    fx.git(&["add", "vendor/lib"]);
    fx.git(&["commit", "-q", "-m", "embed"]);
    let id = "sess-only";
    let (store, _conv) = session(&fx.top, id);
    let moved = turn(&store, id, || {
        git_in(&inner, &["commit", "-q", "--allow-empty", "-m", "two"]);
    })
    .await;
    let staged = turn(&store, id, || {
        fx.write("a.txt", "staged\n");
        fx.git(&["add", "-A"]);
    })
    .await;
    for (number, path) in [(moved, "vendor/lib"), (staged, "a.txt")] {
        let diff = store
            .checkpoints()
            .turn_diff(&store, None, id, number)
            .await
            .unwrap();
        let files: Vec<_> = diff["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["path"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(files, [path], "{diff:#}");
    }
}

/// `git args` with `input` on its stdin.
fn git_fed(dir: &Path, args: &[&str], input: &str) -> String {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), input).unwrap();
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .envs(
            [
                "AUTHOR_NAME",
                "COMMITTER_NAME",
                "AUTHOR_EMAIL",
                "COMMITTER_EMAIL",
            ]
            .map(|key| (format!("GIT_{key}"), "workspacer")),
        )
        .stdin(std::fs::File::open(file.path()).unwrap())
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// Point the checkpoint `name` at a commit, as versions up to 0.171 stored
/// it: the snapshot's tree, HEAD as its parent, and the metadata and record
/// as lines of the message. Returns the commit.
fn to_commit(fx: &Fixture, name: &str) -> String {
    let meta = fx.git(&["cat-file", "blob", &format!("{name}:meta")]);
    let fields: Meta = serde_json::from_str(&meta).unwrap();
    let mut message = format!(
        "Workspacer turn checkpoint ({} {} {})\n\n{meta}\n",
        fields.session, fields.turn, fields.phase
    );
    if fx
        .git(&["ls-tree", "--name-only", name])
        .contains("untracked")
    {
        let record = fx.git(&["cat-file", "blob", &format!("{name}:untracked")]);
        message.push_str(&format!("untracked {record}\n"));
    }
    let tree = format!("{name}:snapshot");
    let tree = fx.git(&["rev-parse", &tree]);
    let mut args = vec!["commit-tree", "--no-gpg-sign", &tree];
    if let Some(head) = &fields.head {
        args.extend(["-p", head]);
    }
    args.extend(["-F", "-"]);
    let commit = git_fed(&fx.top, &args, &message);
    fx.git(&["update-ref", name, &commit]);
    commit
}

/// What every checkpoint ref points at: (ref, type, object).
fn targets(fx: &Fixture) -> Vec<(String, String, String)> {
    fx.git(&[
        "for-each-ref",
        "--format=%(refname) %(objecttype) %(objectname)",
        "refs/workspacer",
    ])
    .lines()
    .map(|line| {
        let mut parts = line.split(' ').map(str::to_owned);
        let mut next = || parts.next().unwrap();
        (next(), next(), next())
    })
    .collect()
}

const DAY_MS: i64 = DAY as i64 * 1000;

/// Write one complete turn of `id`, taken at `at`, straight into the
/// repository.
async fn put_turn(repo: &Repo, id: &str, turn: u64, at: i64) {
    let tree = git_in(&repo.top, &["rev-parse", "HEAD^{tree}"]);
    for phase in ["start", "end"] {
        let meta = Meta {
            session: id.into(),
            turn,
            phase: phase.into(),
            at,
            worktree: repo.top.to_string_lossy().into_owned(),
            ..Meta::default()
        };
        repo.save(
            Save {
                name: &turn_ref(id, turn, phase),
                tree: &tree,
                meta: &meta.to_json(),
                untracked: None,
                keep: None,
                replaces: None,
            },
            far(),
        )
        .await
        .unwrap();
    }
}

/// A fetch never offers the server a checkpoint: only commits of the user's
/// own history.
#[tokio::test]
async fn fetch_does_not_offer_checkpoints_to_the_server() {
    let fx = Fixture::new();
    let remote = fx.root.join("remote");
    git_in(&fx.root, &["clone", "-q", "repo", "remote"]);
    let url = format!("file://{}", remote.display());
    fx.git(&["remote", "add", "origin", &url]);
    fx.git(&["fetch", "-q", "origin"]);
    let id = "sess-fetch";
    let (store, _conv) = session(&fx.top, id);
    for n in 0..3 {
        turn(&store, id, || fx.write("a.txt", &format!("version {n}\n"))).await;
    }
    assert_eq!(fx.refs().len(), 6);
    std::fs::write(remote.join("b.txt"), "new on the server\n").unwrap();
    git_in(&remote, &["commit", "-q", "-am", "ahead"]);
    let trace = fx.root.join("trace");
    let out = Command::new("git")
        .args(["-c", "protocol.version=2", "fetch", "-q", "origin"])
        .current_dir(&fx.top)
        .env("GIT_TRACE_PACKET", &trace)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let trace = std::fs::read_to_string(trace).unwrap();
    let haves: BTreeSet<&str> = trace
        .lines()
        .filter_map(|line| line.split_once("fetch> have ").map(|(_, id)| id.trim()))
        .collect();
    let own = fx.git(&["rev-list", "main"]);
    assert_eq!(haves, own.lines().collect(), "only the branch is offered");
}

/// `gc --prune=now` keeps the snapshot, its metadata and its record, also
/// once the HEAD it was taken on is amended away; in a SHA-256 repository
/// too.
#[tokio::test]
async fn checkpoints_survive_gc_without_the_head_they_were_taken_on() {
    for format in ["sha1", "sha256"] {
        let fx = Fixture::hashed(format);
        fx.write("secret.log", "ignored before the turn\n");
        fx.write("mine.txt", "never committed\n");
        let id = "sess-amended";
        let (store, _conv) = session(&fx.top, id);
        let head = fx.git(&["rev-parse", "HEAD"]);
        let t = turn(&store, id, || {
            fx.write(".gitignore", "ignored/\n");
            fx.write("mine.txt", "the agent's\n");
            fx.write("c.txt", "agent\n");
        })
        .await;
        let collect = || {
            fx.git(&["reflog", "expire", "--expire=now", "--all"]);
            fx.git(&["gc", "-q", "--prune=now"]);
        };
        fx.git(&["commit", "-q", "--amend", "-m", "amended"]);
        collect();
        let exists = Command::new("git")
            .args(["cat-file", "-e", &head])
            .current_dir(&fx.top)
            .output()
            .unwrap();
        assert!(!exists.status.success(), "the old HEAD is really gone");
        let checkpoints = store.checkpoints();
        let list = checkpoints.list(&store, None, id).await.unwrap();
        assert_eq!(list["turns"][0]["files"], 3, "{list:#}");
        let diff = checkpoints.turn_diff(&store, None, id, t).await.unwrap();
        assert_eq!(diff["fileCount"], 3, "{diff:#}");
        let done = checkpoints
            .restore_previewed(&store, None, id, ask(Some(t), None, true))
            .await
            .unwrap();
        assert_eq!(done["headMoved"], true, "HEAD is recorded by name");
        assert_eq!(fx.read("mine.txt").unwrap(), "never committed\n");
        assert_eq!(fx.read("c.txt"), None);
        assert_eq!(fx.read("secret.log").unwrap(), "ignored before the turn\n");
        // The turn goes, and all only it held: the restore can still be
        // undone, and compared with what it put back.
        for phase in ["start", "end"] {
            fx.git(&["update-ref", "-d", &turn_ref(id, t, phase)]);
        }
        collect();
        fx.write("mine.txt", "edited since\n");
        let undo = ask(None, Some(&done["undo"]), true);
        let undone = checkpoints
            .restore_previewed(&store, None, id, undo)
            .await
            .unwrap();
        assert_eq!(names(&undone["outsideChanges"]), ["mine.txt"]);
        assert_eq!(fx.read("mine.txt").unwrap(), "the agent's\n");
        assert_eq!(fx.read("c.txt").unwrap(), "agent\n");
    }
}

/// Checkpoints an earlier version stored as commits list, diff, restore,
/// undo and prune exactly as before.
#[tokio::test]
async fn checkpoints_stored_as_commits_still_work() {
    let fx = Fixture::new();
    fx.write("secret.log", "ignored before the turn\n");
    let id = "sess-old";
    let (store, _conv) = session(&fx.top, id);
    let checkpoints = store.checkpoints();
    let t = turn(&store, id, || {
        fx.write(".gitignore", "ignored/\n");
        fx.write("a.txt", "agent\n");
    })
    .await;
    let list = checkpoints.list(&store, None, id).await.unwrap();
    let diff = checkpoints.turn_diff(&store, None, id, t).await.unwrap();
    for name in fx.refs() {
        to_commit(&fx, &name);
    }
    assert_eq!(checkpoints.list(&store, None, id).await.unwrap(), list);
    assert_eq!(
        checkpoints.turn_diff(&store, None, id, t).await.unwrap(),
        diff
    );
    let done = checkpoints
        .restore_previewed(&store, None, id, ask(Some(t), None, true))
        .await
        .unwrap();
    assert_eq!(done["headMoved"], false);
    assert_eq!(fx.read("a.txt").unwrap(), "one\ntwo\nthree\n");
    assert_eq!(fx.read("secret.log").unwrap(), "ignored before the turn\n");
    to_commit(
        &fx,
        &restore_ref(id, done["undo"].as_str().unwrap().parse().unwrap()),
    );
    checkpoints
        .restore_previewed(&store, None, id, ask(None, Some(&done["undo"]), true))
        .await
        .unwrap();
    assert_eq!(fx.read("a.txt").unwrap(), "agent\n");
    // The next turn is numbered after it, in the new format.
    assert_eq!(
        turn(&store, id, || fx.write("a.txt", "again\n")).await,
        t + 1
    );
    let pruned = checkpoints.prune(&store, None, id, true).await.unwrap();
    assert_eq!(pruned["deleted"], 6);
    assert!(fx.refs().is_empty());
}

/// A sweep rewrites old checkpoints without losing anything, but not ones of
/// the last day; two at once, or one cut short, leave each either old or new.
#[tokio::test]
async fn old_checkpoints_are_rewritten_whole_or_not_at_all() {
    for format in ["sha1", "sha256"] {
        let fx = Fixture::hashed(format);
        fx.write("secret.log", "ignored\n");
        let id = "sess-convert";
        let (store, _conv) = session(&fx.top, id);
        let checkpoints = store.checkpoints();
        for n in 0..3 {
            turn(&store, id, || fx.write("a.txt", &format!("version {n}\n"))).await;
        }
        let new = targets(&fx);
        for name in fx.refs() {
            to_commit(&fx, &name);
        }
        let old = targets(&fx);
        assert!(old.iter().all(|(_, kind, _)| kind == "commit"));
        let repo = Repo::discover(&fx.top, far()).await.unwrap();
        let done = checkpoints.sweep(&store, &repo, now_ms()).await.unwrap();
        assert_eq!(done, Swept::default(), "an older version may use them");
        assert_eq!(targets(&fx), old);

        let stored = repo.stored(far()).await.unwrap();
        assert!(repo.convert(&stored[0], Instant::now()).await.is_err());
        assert_eq!(targets(&fx), old, "cut short: the old ones stand");
        // Two engines at once.
        let later = now_ms() + 2 * DAY_MS;
        let (one, two) = tokio::join!(
            checkpoints.sweep(&store, &repo, later),
            checkpoints.sweep(&store, &repo, later)
        );
        assert_eq!(one.unwrap().converted + two.unwrap().converted, 6);
        assert_eq!(targets(&fx), new, "exactly what would be written now");
        // What was read before is out of date: nothing moves.
        assert!(repo.convert(&stored[0], far()).await.is_err());
        let all: Vec<&Stored> = stored.iter().collect();
        assert!(repo.delete_stored(&all, far()).await.is_err());
        assert_eq!(targets(&fx), new);
    }
}

/// An old checkpoint that cannot be read in full is never rewritten, and one
/// of a format from a newer version is neither misread nor swept away.
#[tokio::test]
async fn checkpoints_that_cannot_be_read_are_left_alone() {
    let fx = Fixture::new();
    let id = "sess-foreign";
    let (store, _conv) = session(&fx.top, id);
    let checkpoints = store.checkpoints();
    let repo = Repo::discover(&fx.top, far()).await.unwrap();
    let t = turn(&store, id, || fx.write("a.txt", "agent\n")).await;
    let end = turn_ref(id, t, "end");
    let commit = to_commit(&fx, &end);
    let broken = git_fed(
        &fx.top,
        &["commit-tree", &format!("{commit}^{{tree}}"), "-F", "-"],
        "Workspacer turn checkpoint\n\n{\"session\":\"cut",
    );
    let unknown = git_fed(&fx.top, &["mktree"], "");
    for object in [broken, unknown] {
        for phase in ["start", "end"] {
            fx.git(&["update-ref", &turn_ref(id, t, phase), &object]);
        }
        let before = targets(&fx);
        let refused = [
            checkpoints.turn_diff(&store, None, id, t).await,
            checkpoints
                .restore(&store, None, id, ask(Some(t), None, false))
                .await,
        ];
        for refused in refused {
            let error = format!("{:?}", refused.unwrap_err());
            assert!(error.contains("cannot read"), "{error}");
        }
        let list = checkpoints.list(&store, None, id).await.unwrap();
        assert_eq!(list["turns"].as_array().unwrap().len(), 1);
        checkpoints
            .sweep(&store, &repo, now_ms() + 2 * DAY_MS)
            .await
            .unwrap();
        assert_eq!(targets(&fx), before);
    }
}

#[test]
fn a_repositorys_bounds_take_the_oldest_and_never_recent_turns_in_use() {
    let now = 100 * DAY_MS;
    let day = |days: i64| Some(now - days * DAY_MS);
    let stored = |name: String, at: Option<i64>| Stored {
        name,
        id: String::new(),
        commit: false,
        at,
    };
    let both = |id: &str, turn: u64, at: Option<i64>| {
        ["start", "end"].map(|phase| stored(turn_ref(id, turn, phase), at))
    };
    let took = |all: &[Stored], live: &str, cap: usize| -> BTreeSet<String> {
        expired(all, |id| id == live, cap, now)
            .into_iter()
            .map(|one| one.name.replace(&format!("{REF_ROOT}/"), ""))
            .collect()
    };
    let set = |names: &[&str]| -> BTreeSet<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    };
    // Age: an ended session's go after 30 days, a live one's do not.
    let mut all = Vec::new();
    all.extend(both("ended", 1, day(31)));
    all.extend(both("ended", 2, day(29)));
    all.push(stored(restore_ref("ended", 7), day(31)));
    all.extend(both("live", 1, day(31)));
    all.push(stored(restore_ref("live", 7), day(31)));
    all.extend(both("newer-format", 1, None));
    all.push(stored(format!("{REF_ROOT}/not/ours"), day(90)));
    let old = set(&["ended/1/start", "ended/1/end", "ended/restore/7"]);
    assert_eq!(took(&all, "live", 100), old);
    // A turn counts from its newest snapshot.
    all[1].at = day(29);
    assert_eq!(took(&all, "live", 100), set(&["ended/restore/7"]));

    // Number: the oldest go first, whichever session they are of.
    let mut all = Vec::new();
    for turn in 1..=20 {
        all.extend(both("ended", turn, day(28 - turn as i64)));
        all.extend(both("other-engine", turn, day(21 - turn as i64)));
    }
    // `other-engine` was active yesterday, `ended` last 8 days ago.
    let gone = took(&all, "", 25);
    assert_eq!(gone.len(), 2 * 15);
    // Everything from 17 days ago back.
    assert!(gone.contains("ended/11/end") && gone.contains("other-engine/4/end"));
    assert!(!gone.contains("ended/12/end") && !gone.contains("other-engine/5/end"));
    // Past the bound by what is in use alone: exactly the recent turns stay.
    let gone = took(&all, "ended", 3);
    let kept: Vec<_> = all
        .iter()
        .filter(|one| !gone.contains(&one.name.replace(&format!("{REF_ROOT}/"), "")))
        .collect();
    assert_eq!(kept.len(), 2 * 2 * RECENT_KEPT);
    assert!(kept
        .iter()
        .all(|one| matches!(split_ref(&one.name), Some((_, RefKind::Turn(11.., _))))));
}

/// Any work tree of the repository sweeps for all of its sessions, one whose
/// folder is gone included; not one an undo is using.
#[tokio::test]
async fn a_turn_sweeps_the_whole_repository_from_any_work_tree() {
    let fx = Fixture::new();
    let wt = fx.root.join("wt");
    fx.git(&["worktree", "add", "-q", "-b", "side", wt.to_str().unwrap()]);
    let gone = Repo::discover(&wt, far()).await.unwrap();
    let old = now_ms() - 31 * DAY_MS;
    put_turn(&gone, "sess-gone", 1, old).await;
    put_turn(&gone, "sess-gone", 2, now_ms() - 20 * DAY_MS).await;
    put_turn(&gone, "sess-undoing", 1, old).await;
    std::fs::remove_dir_all(&wt).unwrap();

    let id = "sess-here";
    let (store, _conv) = session(&fx.top, id);
    let undoing = store.checkpoints().slot("sess-undoing");
    let guard = undoing.lock.lock().await;
    turn(&store, id, || fx.write("a.txt", "agent\n")).await;
    let left = |id: &str| fx.refs().iter().filter(|r| r.contains(id)).count();
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while left("sess-gone") != 2 {
        assert!(std::time::Instant::now() < deadline, "{:?}", fx.refs());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(fx.refs().contains(&turn_ref("sess-gone", 2, "start")));
    assert_eq!(left("sess-undoing"), 2);
    assert_eq!(left(id), 2);
    drop(guard);
    let repo = Repo::discover(&fx.top, far()).await.unwrap();
    let done = store.checkpoints().sweep(&store, &repo, now_ms()).await;
    assert_eq!(done.unwrap().deleted, 2);
    assert_eq!(left("sess-undoing"), 0);
}

/// The sessions sharing `value`'s work tree.
fn shared(value: &Value) -> Vec<String> {
    let ids = value["sharedWith"].as_array().unwrap();
    ids.iter().map(|id| id.as_str().unwrap().into()).collect()
}

/// A preview of going back to before `turn`.
pub(super) async fn preview(store: &SessionStore, id: &str, turn: u64) -> Value {
    let request = ask(Some(turn), None, false);
    store
        .checkpoints()
        .restore(store, None, id, request)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_turn_names_the_sessions_that_worked_in_its_tree_during_it() {
    let fx = Fixture::new();
    // Inside the checkout, and yet a tree of its own.
    let wt = fx.top.join("ignored/wt");
    fx.git(&["worktree", "add", "-q", "-b", "side", wt.to_str().unwrap()]);
    std::fs::create_dir_all(fx.top.join("sub")).unwrap();
    let (store, _conv) = session(&fx.top, "reader");
    let add = |id: &str, dir: &Path| {
        store.register_managed(id, dir.to_str().unwrap(), Provider::Codex);
    };
    add("writer", &fx.top.join("sub"));
    add("elsewhere", &wt);
    add("early", &fx.top);
    add("idle", &fx.top);

    // One that finished before the turn began is not in it.
    turn(&store, "early", || fx.write("early.txt", "early\n")).await;

    // `writer` comes and goes inside `reader`'s turn.
    mode(&store, "reader", SessionMode::Responding);
    until_working(&store, "reader").await;
    mode(&store, "elsewhere", SessionMode::Responding);
    turn(&store, "writer", || fx.write("writer.txt", "w\n")).await;
    fx.write("reader.txt", "r\n");
    mode(&store, "reader", SessionMode::Input);
    let list = until_list(&store, "reader", |l| !complete_turns(l).is_empty()).await;
    let first = &complete_turns(&list)[0];
    assert_eq!(first["files"], 2, "the snapshot holds both sessions' files");
    assert_eq!(shared(first), ["writer"]);
    let writers = store.checkpoints().list(&store, None, "writer").await;
    assert_eq!(shared(&complete_turns(&writers.unwrap())[0]), ["reader"]);

    // The restore says it too, and names who has worked here since.
    let first = first["turn"].as_u64().unwrap();
    assert_eq!(shared(&preview(&store, "reader", first).await), ["writer"]);
    turn(&store, "early", || fx.write("early.txt", "again\n")).await;
    assert_eq!(
        shared(&preview(&store, "reader", first).await),
        ["writer", "early"]
    );

    // An engine that saw none of it reads it from what was recorded.
    let (later, _conv) = session(&fx.top, "reader");
    let known = shared(&preview(&later, "reader", first).await);
    assert_eq!(known.len(), 2, "{known:?}");
    assert!(known.contains(&"early".into()) && known.contains(&"writer".into()));
}

#[tokio::test]
async fn a_session_alone_in_its_tree_shares_it_with_no_one() {
    let fx = Fixture::new();
    let (store, _conv) = session(&fx.top, "solo");
    let first = turn(&store, "solo", || fx.write("a.txt", "1\n")).await;
    turn(&store, "solo", || fx.write("a.txt", "2\n")).await;
    let list = store
        .checkpoints()
        .list(&store, None, "solo")
        .await
        .unwrap();
    assert!(complete_turns(&list).iter().all(|t| shared(t).is_empty()));
    assert!(shared(&preview(&store, "solo", first).await).is_empty());
}

/// What Claude's own rewind gets wrong: it knows only the edits its tools
/// made, so it drops a later hand edit unsaid and leaves what the shell wrote.
#[tokio::test]
async fn a_claude_turn_restores_shell_files_and_says_which_hand_edits_go() {
    let fx = Fixture::new();
    let store = SessionStore::new();
    let conv = ConversationStore::new();
    store.checkpoints().set_timing(fast());
    spawn(store.clone(), conv);
    let id = "claude-1";
    store.register_managed(id, fx.top.to_str().unwrap(), Provider::Claude);
    let n = turn(&store, id, || {
        fx.write("a.txt", "claude's edit\n");
        let made = Command::new("sh")
            .args(["-c", "echo built > from-shell.txt && rm b.txt"])
            .current_dir(&fx.top)
            .status();
        assert!(made.unwrap().success());
    })
    .await;
    // By hand, once the turn is over: to a file it changed, and to another.
    fx.write("a.txt", "claude's edit\nand mine\n");
    fx.write("d.txt", "mine alone\n");

    let checkpoints = store.checkpoints();
    let plan = preview(&store, id, n).await;
    assert_eq!(names(&plan["outsideChanges"]), ["a.txt", "d.txt"]);
    assert_eq!(names(&plan["delete"]), ["from-shell.txt"]);
    assert_eq!(names(&plan["recreate"]), ["b.txt"]);
    let done = checkpoints
        .restore_previewed(&store, None, id, ask(Some(n), None, true))
        .await
        .unwrap();
    assert_eq!(fx.read("a.txt").unwrap(), "one\ntwo\nthree\n");
    assert_eq!(fx.read("from-shell.txt"), None);
    assert_eq!(fx.read("b.txt").unwrap(), "bee\n");

    checkpoints
        .restore_previewed(&store, None, id, ask(None, Some(&done["undo"]), true))
        .await
        .unwrap();
    assert_eq!(fx.read("a.txt").unwrap(), "claude's edit\nand mine\n");
    assert_eq!(fx.read("d.txt").unwrap(), "mine alone\n");
    assert_eq!(fx.read("from-shell.txt").unwrap(), "built\n");
    assert_eq!(fx.read("b.txt"), None);
}
