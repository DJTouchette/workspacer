//! Turn checkpoints against real temporary repositories: capture coverage,
//! the user's index/HEAD/branch, odd names, symbolic links, skips (non-git,
//! merge/rebase, index.lock, budget before hashing), diffs, restore + undo,
//! refusal while working, linked worktrees, pruning, ref survival across
//! fetch/gc/push, and the update-stream hook (approval pauses, flapping).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde_json::Value;
use tokio::time::Instant;

use super::git::{Budget, Repo};
use super::*;
use crate::session::{PendingOwner, PendingWrite, Provider};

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
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let top = root.join("repo");
        std::fs::create_dir_all(&top).unwrap();
        git_in(
            &top,
            &["init", "-q", "--template=", "--initial-branch=main"],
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

fn fast() -> Timing {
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
fn session(cwd: &Path, id: &str) -> (SessionStore, ConversationStore) {
    let store = SessionStore::new();
    let conv = ConversationStore::new();
    store.checkpoints().set_timing(fast());
    spawn(store.clone(), conv.clone());
    store.register_managed(id, cwd.to_str().unwrap(), Provider::Codex);
    (store, conv)
}

fn mode(store: &SessionStore, id: &str, mode: SessionMode) {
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
async fn until_list(store: &SessionStore, id: &str, probe: impl Fn(&Value) -> bool) -> Value {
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

fn complete_turns(list: &Value) -> Vec<Value> {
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
async fn turn(store: &SessionStore, id: &str, work: impl FnOnce()) -> u64 {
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
async fn until_working(store: &SessionStore, id: &str) {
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
        .snapshot_tree(&roomy(), 3, Duration::from_millis(10))
        .await
        .unwrap();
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
        .restore(
            &store,
            None,
            id,
            RestoreRequest {
                turn: Some(t),
                undo: None,
                apply: true,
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
            .snapshot_tree(&roomy(), 0, Duration::ZERO)
            .await
            .unwrap_err();
        assert!(skip.0.contains("in progress"), "{marker}: {skip}");
        if dir {
            std::fs::remove_dir(&path).unwrap();
        } else {
            std::fs::remove_file(&path).unwrap();
        }
    }
    repo.snapshot_tree(&roomy(), 0, Duration::ZERO)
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
        .snapshot_tree(&roomy(), 3, Duration::from_millis(10))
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
    repo.snapshot_tree(&roomy(), 50, Duration::from_millis(10))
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
        .snapshot_tree(&roomy(), 0, Duration::ZERO)
        .await
        .unwrap();
    let big: String = (0..40_000)
        .map(|n| format!("line {n} of a big file\n"))
        .collect();
    fx.write("big.txt", &big);
    let after = repo
        .snapshot_tree(&roomy(), 0, Duration::ZERO)
        .await
        .unwrap();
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
        .restore(
            &store,
            None,
            id,
            RestoreRequest {
                turn: Some(t),
                undo: None,
                apply: false,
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
        .restore(
            &store,
            None,
            id,
            RestoreRequest {
                turn: Some(t),
                undo: None,
                apply: false,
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
        .restore(
            &store,
            None,
            id,
            RestoreRequest {
                turn: Some(t),
                undo: None,
                apply: true,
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
        .restore(
            &store,
            None,
            id,
            RestoreRequest {
                turn: None,
                undo: Some(undo),
                apply: true,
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
        .restore(
            &store,
            None,
            id,
            RestoreRequest {
                turn: Some(t),
                undo: None,
                apply: true,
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
        .restore(
            &store,
            None,
            id,
            RestoreRequest {
                turn: None,
                undo: Some(applied["undo"].as_str().unwrap().into()),
                apply: true,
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
        .restore(
            &store,
            None,
            id,
            RestoreRequest {
                turn: Some(t),
                undo: None,
                apply: true,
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
        .restore(
            &store,
            None,
            id,
            RestoreRequest {
                turn: Some(t),
                undo: None,
                apply: true,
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
        .restore(
            &store,
            None,
            id,
            RestoreRequest {
                turn: Some(t),
                undo: None,
                apply: true,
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
        .restore(
            &store,
            None,
            id,
            RestoreRequest {
                turn: Some(t),
                undo: None,
                apply: false,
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
        .restore(
            &store,
            None,
            id,
            RestoreRequest {
                turn: Some(t),
                undo: None,
                apply: false,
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
        .restore(
            &store,
            None,
            id,
            RestoreRequest {
                turn: Some(t),
                undo: None,
                apply: true,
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
        .restore(
            &other,
            None,
            id,
            RestoreRequest {
                turn: Some(t),
                undo: None,
                apply: true,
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
            .restore(
                &store,
                None,
                id,
                RestoreRequest {
                    turn: Some(4),
                    undo: None,
                    apply: true,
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
