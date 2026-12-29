//! A restore, and code that arrived from a remote since its checkpoint:
//! fast-forwards, merges, rebases, squash merges, pulls between turns, local
//! edits upstream changed too, and what still counts as the agent's.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::tests::*;
use super::*;

/// A [`Fixture`] with an `origin`, and a teammate's clone that pushes to it.
struct Shared {
    fx: Fixture,
    mate: PathBuf,
    store: SessionStore,
    _conv: ConversationStore,
}

const ID: &str = "sess-upstream";

impl Shared {
    fn new() -> Self {
        let fx = Fixture::new();
        fx.write("shared.txt", &numbered(1..=30, &[]));
        fx.git(&["add", "-A"]);
        fx.git(&["commit", "-q", "-m", "shared"]);
        let origin = fx.root.join("origin.git");
        let mate = fx.root.join("mate");
        git_in(
            &fx.root,
            &["clone", "-q", "--bare", "repo", origin.to_str().unwrap()],
        );
        fx.git(&["remote", "add", "origin", origin.to_str().unwrap()]);
        fx.git(&["fetch", "-q", "origin"]);
        fx.git(&["branch", "-q", "-u", "origin/main"]);
        git_in(
            &fx.root,
            &[
                "clone",
                "-q",
                origin.to_str().unwrap(),
                mate.to_str().unwrap(),
            ],
        );
        let (store, conv) = session(&fx.top, ID);
        Self {
            fx,
            mate,
            store,
            _conv: conv,
        }
    }

    /// The teammate commits `files` (`None` deletes one) and pushes them.
    fn teammate(&self, files: &[(&str, Option<&str>)]) {
        git_in(&self.mate, &["pull", "-q", "--ff-only"]);
        for (path, text) in files {
            let full = self.mate.join(path);
            match text {
                Some(text) => std::fs::write(full, text).unwrap(),
                None => std::fs::remove_file(full).unwrap(),
            }
        }
        git_in(&self.mate, &["add", "-A"]);
        git_in(&self.mate, &["commit", "-q", "-m", "teammate"]);
        git_in(&self.mate, &["push", "-q", "origin", "main"]);
    }

    async fn turn(&self, work: impl FnOnce()) -> u64 {
        turn(&self.store, ID, work).await
    }

    async fn preview(&self, turn: u64) -> Value {
        preview(&self.store, ID, turn).await
    }

    async fn restore(&self, turn: Option<u64>, undo: Option<&Value>) -> Value {
        self.store
            .checkpoints()
            .restore_previewed(&self.store, None, ID, ask(turn, undo, true))
            .await
            .unwrap()
    }

    fn status(&self) -> String {
        self.fx.git(&["status", "--porcelain"])
    }
}

/// Lines `range`, with `(line, text)` replaced.
fn numbered(range: std::ops::RangeInclusive<u32>, edits: &[(u32, &str)]) -> String {
    range
        .map(|n| match edits.iter().find(|(line, _)| *line == n) {
            Some((_, text)) => format!("{text}\n"),
            None => format!("line {n}\n"),
        })
        .collect()
}

fn read(dir: &Path, rel: &str) -> Option<String> {
    std::fs::read_to_string(dir.join(rel)).ok()
}

impl Shared {
    async fn diff(&self, turn: u64) -> Value {
        let checkpoints = self.store.checkpoints();
        checkpoints
            .turn_diff(&self.store, None, ID, turn)
            .await
            .unwrap()
    }
}

fn paths(diff: &Value) -> Vec<String> {
    let files = diff["files"].as_array().unwrap();
    let path = |f: &Value| f["path"].as_str().unwrap().to_owned();
    files.iter().map(path).collect()
}

#[tokio::test]
async fn a_turns_changes_leave_out_what_it_pulled() {
    for how in [&["--no-rebase", "--no-edit"][..], &["--rebase"][..]] {
        let s = Shared::new();
        let t = s
            .turn(|| {
                s.fx.write("shared.txt", &numbered(1..=30, &[(15, "agent")]));
                s.fx.git(&["commit", "-q", "-am", "agent"]);
                s.teammate(&[
                    ("shared.txt", Some(&numbered(1..=30, &[(3, "upstream")]))),
                    ("a.txt", Some("upstream a\n")),
                    ("new-upstream.txt", Some("upstream\n")),
                ]);
                s.fx.git(&[&["pull", "-q"], how].concat());
                s.fx.write("mine.txt", "the agent's\n");
            })
            .await;
        // The trees it compares outlive a collection.
        s.fx.git(&["gc", "-q", "--prune=now"]);
        let diff = s.diff(t).await;
        assert_eq!(paths(&diff), ["mine.txt", "shared.txt"], "{how:?}");
        assert_eq!(diff["insertions"], 2);
        assert_eq!(diff["deletions"], 1);
        assert_eq!(diff["pulledFiles"], 3);
        assert_eq!(diff["mixedFiles"], 0);
        assert_eq!(diff["pulledUnknown"], false);
        let patch = diff["patch"].as_str().unwrap();
        assert!(patch.contains("+agent") && !patch.contains("+upstream"));
        let list = s
            .store
            .checkpoints()
            .list(&s.store, None, ID)
            .await
            .unwrap();
        assert_eq!(list["turns"][0]["files"], 2, "{list:#}");
    }
}

#[tokio::test]
async fn a_turn_that_only_pulled_changed_nothing() {
    let s = Shared::new();
    s.fx.write("mine.txt", "from before\n");
    mode(&s.store, ID, SessionMode::Responding);
    until_working(&s.store, ID).await;
    s.teammate(&[("a.txt", Some("upstream a\n"))]);
    s.fx.git(&["pull", "-q", "--ff-only"]);
    mode(&s.store, ID, SessionMode::Input);
    until_list(&s.store, ID, |l| {
        l["working"] == false && l["turns"].as_array().unwrap().is_empty()
    })
    .await;
    assert_eq!(s.fx.refs(), Vec::<String>::new());
}

/// HEAD moves onto upstream's commits, and not one file does.
#[tokio::test]
async fn moving_only_head_onto_upstream_changes_nothing() {
    let s = Shared::new();
    mode(&s.store, ID, SessionMode::Responding);
    until_working(&s.store, ID).await;
    s.teammate(&[("a.txt", Some("upstream a\n")), ("n.txt", Some("new\n"))]);
    s.fx.git(&["fetch", "-q"]);
    s.fx.git(&["reset", "-q", "--soft", "origin/main"]);
    mode(&s.store, ID, SessionMode::Input);
    until_list(&s.store, ID, |l| {
        l["working"] == false && l["turns"].as_array().unwrap().is_empty()
    })
    .await;
    assert_eq!(s.fx.refs(), Vec::<String>::new());
}

/// A pull moves the commit recorded for a submodule, not its checkout. What
/// was ignored when the turn began is in neither snapshot.
#[tokio::test]
async fn a_pull_that_leaves_a_file_alone_does_not_show_it_changed() {
    let s = Shared::new();
    let sub = s.fx.root.join("sub");
    git_in(&s.fx.root, &["clone", "-q", "repo", "sub"]);
    let add = [
        "-c",
        "protocol.file.allow=always",
        "submodule",
        "--quiet",
        "add",
    ];
    s.fx.git(&[&add[..], &[sub.to_str().unwrap(), "sm"]].concat());
    s.fx.write(".gitignore", "dist/\n");
    s.fx.git(&["add", "-A"]);
    s.fx.git(&["commit", "-q", "-m", "submodule"]);
    s.fx.git(&["push", "-q", "origin", "HEAD:main"]);
    std::fs::create_dir_all(s.fx.top.join("dist")).unwrap();
    s.fx.write("dist/out.js", "built\n");
    let t = s
        .turn(|| {
            git_in(&s.mate, &["pull", "-q", "--ff-only"]);
            let to = git_in(&s.mate, &["rev-parse", "HEAD"]);
            let entry = format!("160000,{},sm", to.trim());
            git_in(&s.mate, &["update-index", "--cacheinfo", &entry]);
            std::fs::create_dir_all(s.mate.join("dist")).unwrap();
            std::fs::write(s.mate.join("dist/keep.txt"), "kept\n").unwrap();
            git_in(&s.mate, &["add", "-f", "dist/keep.txt"]);
            std::fs::write(s.mate.join("a.txt"), "upstream a\n").unwrap();
            git_in(&s.mate, &["add", "a.txt"]);
            git_in(&s.mate, &["commit", "-q", "-m", "bump"]);
            git_in(&s.mate, &["push", "-q", "origin", "main"]);
            s.fx.git(&["pull", "-q", "--ff-only", "--no-recurse-submodules"]);
            s.fx.write("mine.txt", "the agent's\n");
        })
        .await;
    let diff = s.diff(t).await;
    assert_eq!(paths(&diff), ["mine.txt"], "{diff:#}");
    assert_eq!(diff["pulledFiles"], 1);
}

#[tokio::test]
async fn a_file_that_cannot_be_split_is_counted_whole_and_said() {
    let s = Shared::new();
    s.fx.write("a.txt", "one\nuser\nthree\n");
    let t = s
        .turn(|| {
            s.teammate(&[("a.txt", Some("one\nupstream\nthree\n"))]);
            s.fx.git(&["checkout", "-q", "--", "."]);
            s.fx.git(&["pull", "-q", "--ff-only"]);
        })
        .await;
    let diff = s.diff(t).await;
    assert_eq!(paths(&diff), ["a.txt"]);
    assert_eq!(
        (&diff["pulledFiles"], &diff["mixedFiles"]),
        (&0.into(), &1.into())
    );
}

#[tokio::test]
async fn a_fast_forward_pull_survives_a_restore() {
    let s = Shared::new();
    let t = s
        .turn(|| {
            s.teammate(&[
                ("a.txt", Some("upstream a\n")),
                ("new-upstream.txt", Some("upstream new\n")),
                ("b.txt", None),
            ]);
            s.fx.git(&["pull", "-q", "--ff-only"]);
            s.fx.write("mine.txt", "the agent's\n");
            s.fx.write("d.txt", "the agent rewrote d\n");
        })
        .await;
    let applied = s.restore(Some(t), None).await;
    assert_eq!(applied["applied"], true);
    assert_eq!(s.fx.read("a.txt").unwrap(), "upstream a\n", "{applied:#}");
    assert_eq!(s.fx.read("new-upstream.txt").unwrap(), "upstream new\n");
    assert_eq!(s.fx.read("b.txt"), None, "upstream deleted it");
    assert_eq!(s.fx.read("mine.txt"), None);
    assert_eq!(names(&applied["delete"]), ["mine.txt"]);
    assert_eq!(names(&applied["restore"]), ["d.txt"]);
    assert_eq!(s.status(), "", "nothing is left changed");
}

#[tokio::test]
async fn undoing_a_restore_after_a_pull_brings_the_agents_work_back() {
    let s = Shared::new();
    let t = s
        .turn(|| {
            s.teammate(&[("a.txt", Some("upstream a\n"))]);
            s.fx.git(&["pull", "-q", "--ff-only"]);
            s.fx.write("mine.txt", "the agent's\n");
        })
        .await;
    let applied = s.restore(Some(t), None).await;
    assert_eq!(applied["pulledFiles"], 1);
    // Another pull before the undo stays too.
    s.teammate(&[("b.txt", Some("upstream b\n"))]);
    s.fx.git(&["pull", "-q", "--ff-only"]);
    let undone = s.restore(None, Some(&applied["undo"])).await;
    assert_eq!(undone["outsideChanges"], serde_json::json!([]));
    assert_eq!(s.fx.read("mine.txt").unwrap(), "the agent's\n");
    assert_eq!(s.fx.read("a.txt").unwrap(), "upstream a\n");
    assert_eq!(s.fx.read("b.txt").unwrap(), "upstream b\n");
}

#[tokio::test]
async fn a_pull_between_two_turns_survives_a_restore_to_the_first() {
    let s = Shared::new();
    let first = s.turn(|| s.fx.write("one.txt", "1\n")).await;
    s.teammate(&[("a.txt", Some("upstream a\n"))]);
    s.fx.git(&["pull", "-q", "--ff-only"]);
    s.turn(|| s.fx.write("two.txt", "2\n")).await;
    let applied = s.restore(Some(first), None).await;
    assert_eq!(names(&applied["delete"]), ["one.txt", "two.txt"]);
    assert_eq!(applied["outsideChanges"], serde_json::json!([]));
    assert_eq!(s.status(), "");
    assert_eq!(s.fx.read("a.txt").unwrap(), "upstream a\n");
}

/// The agent's commits on both sides of a merge and a rebase go; upstream's
/// lines in the very same file stay.
#[tokio::test]
async fn merged_and_rebased_work_goes_without_upstreams_lines() {
    for how in [&["--no-rebase", "--no-edit"][..], &["--rebase"][..]] {
        let s = Shared::new();
        // Committed here before the turn: stays, whatever hash it gets.
        s.fx.write("shared.txt", &numbered(1..=30, &[(25, "mine before")]));
        s.fx.git(&["commit", "-q", "-am", "before the turn"]);
        let t = s
            .turn(|| {
                s.fx.write(
                    "shared.txt",
                    &numbered(1..=30, &[(25, "mine before"), (15, "agent")]),
                );
                s.fx.write("mine.txt", "the agent's\n");
                s.fx.git(&["add", "-A"]);
                s.fx.git(&["commit", "-q", "-m", "agent"]);
                s.teammate(&[
                    ("shared.txt", Some(&numbered(1..=30, &[(3, "upstream")]))),
                    ("a.txt", Some("upstream a\n")),
                ]);
                s.fx.git(&[&["pull", "-q"], how].concat());
                s.fx.git(&["push", "-q", "origin", "main"]);
            })
            .await;
        let applied = s.restore(Some(t), None).await;
        assert_eq!(
            s.fx.read("shared.txt").unwrap(),
            numbered(1..=30, &[(3, "upstream"), (25, "mine before")]),
            "{how:?}: {applied:#}"
        );
        assert_eq!(s.fx.read("a.txt").unwrap(), "upstream a\n");
        assert_eq!(s.fx.read("mine.txt"), None);
        assert_eq!(applied["skipped"], serde_json::json!([]));
    }
}

/// The agent's own work comes back through the remote: its pull request was
/// merged, or squashed, and more landed before the pull.
#[tokio::test]
async fn work_that_came_back_from_the_remote_is_still_the_agents() {
    for squash in [false, true] {
        let s = Shared::new();
        let t = s
            .turn(|| {
                s.fx.git(&["switch", "-q", "-c", "feature"]);
                s.fx.write("shared.txt", &numbered(1..=30, &[(15, "agent")]));
                s.fx.write("mine.txt", "one\n");
                s.fx.git(&["add", "-A"]);
                s.fx.git(&["commit", "-q", "-m", "agent"]);
                s.fx.write("mine.txt", "two\n");
                s.fx.git(&["commit", "-q", "-am", "agent again"]);
                s.fx.git(&["push", "-q", "origin", "feature"]);
                s.teammate(&[("a.txt", Some("upstream a\n"))]);
                git_in(&s.mate, &["fetch", "-q", "origin"]);
                if squash {
                    git_in(&s.mate, &["merge", "-q", "--squash", "origin/feature"]);
                    git_in(&s.mate, &["commit", "-q", "-m", "squashed"]);
                } else {
                    git_in(
                        &s.mate,
                        &["merge", "-q", "--no-ff", "--no-edit", "origin/feature"],
                    );
                }
                git_in(&s.mate, &["push", "-q", "origin", "main"]);
                s.teammate(&[(
                    "shared.txt",
                    Some(&numbered(1..=30, &[(15, "agent"), (3, "upstream")])),
                )]);
                s.fx.git(&["switch", "-q", "main"]);
                s.fx.git(&["pull", "-q", "--ff-only"]);
            })
            .await;
        let applied = s.restore(Some(t), None).await;
        assert_eq!(
            s.fx.read("shared.txt").unwrap(),
            numbered(1..=30, &[(3, "upstream")]),
            "squash {squash}: {applied:#}"
        );
        assert_eq!(names(&applied["delete"]), ["mine.txt"]);
        assert_eq!(s.fx.read("a.txt").unwrap(), "upstream a\n");
    }
}

#[tokio::test]
async fn edits_from_before_the_turn_keep_their_place_beside_upstreams() {
    let s = Shared::new();
    // Uncommitted when the turn begins: one apart from upstream's change to
    // the same file, one on the same line.
    s.fx.write("shared.txt", &numbered(1..=30, &[(25, "user")]));
    s.fx.write("a.txt", "one\nuser\nthree\n");
    let t = s
        .turn(|| {
            s.teammate(&[
                ("shared.txt", Some(&numbered(1..=30, &[(3, "upstream")]))),
                ("a.txt", Some("one\nupstream\nthree\n")),
            ]);
            s.fx.git(&["checkout", "-q", "--", "."]);
            s.fx.git(&["pull", "-q", "--ff-only"]);
            s.fx.write("mine.txt", "the agent's\n");
        })
        .await;
    let applied = s.restore(Some(t), None).await;
    assert_eq!(
        s.fx.read("shared.txt").unwrap(),
        numbered(1..=30, &[(3, "upstream"), (25, "user")])
    );
    assert_eq!(s.fx.read("a.txt").unwrap(), "one\nupstream\nthree\n");
    let skipped = skipped_reasons(&applied);
    assert_eq!(skipped.len(), 1, "{applied:#}");
    assert_eq!(skipped[0].0, "a.txt");
    assert!(skipped[0].1.contains("pulled since"), "{skipped:?}");
    assert_eq!(s.fx.read("mine.txt"), None);
}

#[tokio::test]
async fn a_local_branch_merged_in_is_taken_back() {
    let s = Shared::new();
    s.fx.git(&["switch", "-q", "-c", "topic"]);
    s.fx.write("topic.txt", "local work\n");
    s.fx.git(&["add", "-A"]);
    s.fx.git(&["commit", "-q", "-m", "topic"]);
    s.fx.git(&["switch", "-q", "main"]);
    let t = s
        .turn(|| {
            s.fx.git(&["merge", "-q", "--no-edit", "topic"]);
        })
        .await;
    let applied = s.restore(Some(t), None).await;
    assert_eq!(names(&applied["delete"]), ["topic.txt"]);
    assert_eq!(applied["pulledFiles"], 0);
}

/// Without a reflog, a commit's date says whether it can be the agent's.
#[tokio::test]
async fn without_a_reflog_pushed_work_is_still_taken_back() {
    let s = Shared::new();
    s.fx.git(&["config", "core.logAllRefUpdates", "false"]);
    std::fs::remove_dir_all(s.fx.top.join(".git/logs")).unwrap();
    s.teammate(&[("a.txt", Some("upstream a\n"))]);
    // Dates are whole seconds.
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    let t = s
        .turn(|| {
            s.fx.git(&["pull", "-q", "--ff-only"]);
            s.fx.write("mine.txt", "the agent's\n");
            s.fx.git(&["add", "-A"]);
            s.fx.git(&["commit", "-q", "-m", "agent"]);
            s.fx.git(&["push", "-q", "origin", "main"]);
        })
        .await;
    let applied = s.restore(Some(t), None).await;
    assert_eq!(names(&applied["delete"]), ["mine.txt"]);
    assert_eq!(s.fx.read("a.txt").unwrap(), "upstream a\n");
}

/// A pull from an address, with no remote-tracking branch to show for it.
#[tokio::test]
async fn a_pull_without_a_remote_is_still_upstreams() {
    let s = Shared::new();
    s.fx.git(&["remote", "remove", "origin"]);
    let origin = s.fx.root.join("origin.git");
    let t = s
        .turn(|| {
            s.teammate(&[("a.txt", Some("upstream a\n"))]);
            s.fx.git(&["pull", "-q", "--ff-only", origin.to_str().unwrap(), "main"]);
            s.fx.write("mine.txt", "the agent's\n");
        })
        .await;
    s.restore(Some(t), None).await;
    assert_eq!(s.fx.read("a.txt").unwrap(), "upstream a\n");
    assert_eq!(s.fx.read("mine.txt"), None);
}

/// Binary files, a file replaced by a folder, names git would quote, and an
/// executable bit.
#[tokio::test]
async fn unusual_pulled_files_survive_a_restore() {
    let s = Shared::new();
    let odd = "höhe \"q\" [x].txt";
    let t = s
        .turn(|| {
            git_in(&s.mate, &["rm", "-q", "b.txt"]);
            std::fs::create_dir(s.mate.join("b.txt")).unwrap();
            std::fs::write(s.mate.join("b.txt/inner"), "in\n").unwrap();
            std::fs::write(s.mate.join("pic.bin"), [0u8, 1, 0, 255]).unwrap();
            git_in(&s.mate, &["add", "-A"]);
            git_in(&s.mate, &["update-index", "--chmod=+x", "d.txt"]);
            git_in(&s.mate, &["commit", "-q", "-m", "odd"]);
            git_in(&s.mate, &["push", "-q", "origin", "main"]);
            git_in(&s.mate, &["reset", "-q", "--hard"]);
            if !cfg!(windows) {
                s.teammate(&[(odd, Some("odd\n"))]);
            }
            s.fx.git(&["pull", "-q", "--ff-only"]);
            s.fx.write("mine.txt", "the agent's\n");
        })
        .await;
    let applied = s.restore(Some(t), None).await;
    assert_eq!(names(&applied["delete"]), ["mine.txt"], "{applied:#}");
    assert_eq!(names(&applied["restore"]), Vec::<String>::new());
    assert_eq!(names(&applied["recreate"]), Vec::<String>::new());
    assert_eq!(s.status(), "");
    assert_eq!(read(&s.fx.top, "b.txt/inner").unwrap(), "in\n");
}

/// A preview, then a fetch that turns a local commit into a pulled one: the
/// plan is another, so the confirm is refused.
#[tokio::test]
async fn a_confirm_is_bound_to_where_the_preview_would_go() {
    let s = Shared::new();
    s.teammate(&[("a.txt", Some("upstream a\n"))]);
    let tip = git_in(&s.mate, &["rev-parse", "HEAD"]);
    let pack = s.fx.root.join("work.bundle");
    git_in(
        &s.mate,
        &["bundle", "create", "-q", pack.to_str().unwrap(), "main"],
    );
    let t = s
        .turn(|| {
            s.fx.git(&["bundle", "unbundle", pack.to_str().unwrap()]);
            s.fx.git(&["reset", "-q", "--hard", &tip]);
        })
        .await;
    let seen = s.preview(t).await;
    assert_eq!(names(&seen["restore"]), ["a.txt"]);
    s.fx.git(&["fetch", "-q", "origin"]);
    let mut confirm = ask(Some(t), None, true);
    confirm.preview_tree = seen["previewTree"].as_str().map(str::to_owned);
    let refused = s
        .store
        .checkpoints()
        .restore(&s.store, None, ID, confirm)
        .await;
    assert!(
        matches!(refused, Err(CheckpointError::Conflict(_))),
        "{refused:?}"
    );
    assert_eq!(s.preview(t).await["restore"], serde_json::json!([]));
}

#[tokio::test]
async fn an_upstream_rename_keeps_edits_from_before_the_turn() {
    let s = Shared::new();
    s.fx.write("shared.txt", &numbered(1..=30, &[(25, "mine before")]));
    s.fx.git(&["commit", "-q", "-am", "before the turn"]);
    let t = s
        .turn(|| {
            git_in(&s.mate, &["mv", "shared.txt", "moved.txt"]);
            s.teammate(&[("a.txt", Some("up\n"))]);
            s.fx.git(&["pull", "-q", "--rebase"]);
            s.fx.write("mine.txt", "agent\n");
        })
        .await;
    assert!(s.fx.read("moved.txt").unwrap().contains("mine before"));
    let a = s.restore(Some(t), None).await;
    assert!(s.fx.read("moved.txt").unwrap().contains("mine before"));
    assert_eq!(names(&a["delete"]), ["mine.txt"], "{a:#}");
    assert_eq!(a["skipped"], serde_json::json!([]));
    assert_eq!(s.status(), "");
}

#[tokio::test]
async fn another_branch_checked_out_since_is_said() {
    let s = Shared::new();
    git_in(&s.mate, &["push", "-q", "origin", "main:release"]);
    s.teammate(&[
        ("a.txt", Some("main newer\n")),
        ("mainonly.txt", Some("m\n")),
    ]);
    git_in(
        &s.mate,
        &["switch", "-q", "-c", "release", "origin/release"],
    );
    std::fs::write(s.mate.join("d.txt"), "release fix\n").unwrap();
    git_in(&s.mate, &["commit", "-qam", "rel"]);
    git_in(&s.mate, &["push", "-q", "origin", "release"]);
    s.fx.git(&["pull", "-q", "--ff-only"]);
    let t = s
        .turn(|| {
            s.fx.git(&["switch", "-q", "-c", "release", "origin/release"]);
            s.fx.write("mine.txt", "agent\n");
        })
        .await;
    let a = s.restore(Some(t), None).await;
    assert_eq!(
        a["switched"],
        serde_json::json!({"from": "main", "to": "release"})
    );
    assert_eq!(s.fx.read("d.txt").unwrap(), "release fix\n");
}

#[tokio::test]
async fn a_teammates_commit_rebased_here_is_still_theirs() {
    let s = Shared::new();
    s.fx.git(&["push", "-q", "origin", "main:feature"]);
    s.fx.git(&["fetch", "-q"]);
    s.fx.git(&["switch", "-q", "-c", "feature", "origin/feature"]);
    let t = s
        .turn(|| {
            s.teammate(&[("a.txt", Some("main newer\n"))]);
            git_in(&s.mate, &["fetch", "-q"]);
            git_in(
                &s.mate,
                &["switch", "-q", "-c", "feature", "origin/feature"],
            );
            std::fs::write(s.mate.join("colleague.txt"), "colleague\n").unwrap();
            git_in(&s.mate, &["add", "-A"]);
            git_in(&s.mate, &["commit", "-qm", "colleague"]);
            git_in(&s.mate, &["push", "-q", "origin", "feature"]);
            s.fx.git(&["pull", "-q", "--ff-only"]);
            s.fx.git(&["rebase", "-q", "origin/main"]);
            s.fx.git(&["push", "-qf", "origin", "feature"]);
            s.fx.write("mine.txt", "agent\n");
        })
        .await;
    let a = s.restore(Some(t), None).await;
    assert_eq!(names(&a["delete"]), ["mine.txt"], "{a:#}");
    assert_eq!(s.fx.read("colleague.txt").unwrap(), "colleague\n");
    assert_eq!(a["switched"], Value::Null);
}

#[tokio::test]
async fn squashed_work_a_teammate_built_on_is_listed_when_it_stays() {
    let s = Shared::new();
    let t = s
        .turn(|| {
            s.fx.git(&["switch", "-q", "-c", "feature"]);
            s.fx.write("shared.txt", &numbered(1..=30, &[(15, "agent")]));
            s.fx.write("mine.txt", "agent 1\nagent 2\nagent 3\n");
            s.fx.git(&["add", "-A"]);
            s.fx.git(&["commit", "-q", "-m", "agent"]);
            s.fx.git(&["push", "-q", "origin", "feature"]);
            git_in(&s.mate, &["fetch", "-q", "origin"]);
            git_in(&s.mate, &["merge", "-q", "--squash", "origin/feature"]);
            git_in(&s.mate, &["commit", "-q", "-m", "squashed"]);
            git_in(&s.mate, &["push", "-q", "origin", "main"]);
            s.teammate(&[
                (
                    "shared.txt",
                    Some(&numbered(1..=30, &[(15, "agent"), (16, "upstream")])),
                ),
                ("mine.txt", Some("agent 1\nagent 2\nagent 3\nupstream\n")),
            ]);
            s.fx.git(&["switch", "-q", "main"]);
            s.fx.git(&["pull", "-q", "--ff-only"]);
        })
        .await;
    let a = s.restore(Some(t), None).await;
    let skipped: Vec<String> = skipped_reasons(&a).into_iter().map(|s| s.0).collect();
    assert_eq!(skipped, ["mine.txt", "shared.txt"], "{a:#}");
    assert_eq!(a["pulledFiles"], 0);
}

#[tokio::test]
async fn edits_made_in_a_merge_are_listed_when_they_stay() {
    let s = Shared::new();
    let t = s
        .turn(|| {
            s.fx.write("x.txt", "x\n");
            s.fx.git(&["add", "-A"]);
            s.fx.git(&["commit", "-q", "-m", "agent"]);
            s.teammate(&[("a.txt", Some("up\n"))]);
            s.fx.git(&["fetch", "-q"]);
            s.fx.git(&["merge", "-q", "--no-commit", "origin/main"]);
            s.fx.write("d.txt", "agent in the merge\n");
            s.fx.write("evil.txt", "agent in the merge\n");
            s.fx.git(&["add", "-A"]);
            s.fx.git(&["commit", "-q", "-m", "merge"]);
            s.fx.git(&["push", "-q", "origin", "main"]);
            s.teammate(&[("b.txt", Some("up2\n"))]);
            s.fx.git(&["pull", "-q", "--ff-only"]);
        })
        .await;
    let a = s.restore(Some(t), None).await;
    let skipped: Vec<String> = skipped_reasons(&a).into_iter().map(|s| s.0).collect();
    assert_eq!(skipped, ["d.txt", "evil.txt"], "{a:#}");
    assert_eq!(names(&a["delete"]), ["x.txt"]);
    assert_eq!(s.fx.read("a.txt").unwrap(), "up\n");
}

#[tokio::test]
async fn a_shallow_clones_next_fetch_survives_a_restore() {
    let s = Shared::new();
    let url = format!("file://{}", s.fx.root.join("origin.git").display());
    let c = s.fx.root.join("shallow");
    git_in(
        &s.fx.root,
        &["clone", "-q", "--depth", "1", &url, "shallow"],
    );
    let (store, _conv) = session(&c, "sess-sh");
    let t = turn(&store, "sess-sh", || {
        s.teammate(&[("a.txt", Some("up\n")), ("b.txt", None)]);
        s.teammate(&[("d.txt", Some("up\n"))]);
        git_in(&c, &["fetch", "-q", "--depth", "1"]);
        git_in(&c, &["reset", "-q", "--hard", "origin/main"]);
        std::fs::write(c.join("mine.txt"), "agent\n").unwrap();
    })
    .await;
    let a = store
        .checkpoints()
        .restore_previewed(&store, None, "sess-sh", ask(Some(t), None, true))
        .await
        .unwrap();
    assert_eq!(names(&a["delete"]), ["mine.txt"], "{a:#}");
    assert_eq!(a["skipped"], serde_json::json!([]));
    assert_eq!(git_in(&c, &["status", "--porcelain"]), "");
}

#[tokio::test]
async fn an_upstream_fix_picked_early_is_still_upstreams() {
    let s = Shared::new();
    let t = s
        .turn(|| {
            s.teammate(&[("a.txt", Some("up fix\n"))]);
            s.fx.git(&["commit", "-q", "--allow-empty", "-m", "x"]);
            s.fx.git(&["fetch", "-q"]);
            s.fx.git(&["cherry-pick", "origin/main"]);
            s.teammate(&[("b.txt", Some("up\n"))]);
            s.fx.git(&["pull", "-q", "--rebase"]);
            s.fx.write("mine.txt", "agent\n");
        })
        .await;
    let a = s.restore(Some(t), None).await;
    assert_eq!(s.fx.read("a.txt").unwrap(), "up fix\n", "{a:#}");
    assert_eq!(s.fx.read("b.txt").unwrap(), "up\n");
}

#[tokio::test]
async fn what_was_pulled_stays_pulled_after_the_next_fetch() {
    let s = Shared::new();
    let t = s
        .turn(|| {
            s.teammate(&[("a.txt", Some("up fix\n"))]);
            git_in(&s.mate, &["push", "-q", "origin", "main:refs/pull/1/head"]);
            git_in(&s.mate, &["push", "-qf", "origin", "HEAD~1:main"]);
            s.fx.git(&["fetch", "-q", "origin", "pull/1/head"]);
            s.fx.git(&["merge", "-q", "--ff-only", "FETCH_HEAD"]);
            s.fx.write("mine.txt", "agent\n");
        })
        .await;
    let before = s.preview(t).await;
    assert_eq!(names(&before["delete"]), ["mine.txt"], "{before:#}");
    s.fx.git(&["fetch", "-q"]);
    let after = s.preview(t).await;
    assert_eq!(names(&after["restore"]), Vec::<String>::new());
    assert_eq!(after["previewTree"], before["previewTree"]);
}

#[tokio::test]
async fn a_file_ignored_before_upstream_dropped_the_rule_is_never_deleted() {
    let (fx, store, _c) = overflowing("ignored/\n*.log\n*.o\ndata/\n", "sess-ov");
    let origin = fx.root.join("origin.git");
    git_in(&fx.root, &["clone", "-q", "--bare", "repo", "origin.git"]);
    fx.git(&["remote", "add", "origin", origin.to_str().unwrap()]);
    git_in(&fx.root, &["clone", "-q", "origin.git", "mate"]);
    fx.write("data/precious.txt", "users own\n");
    let t = turn(&store, "sess-ov", || {
        std::fs::write(fx.root.join("mate/.gitignore"), "ignored/\n*.log\n*.o\n").unwrap();
        git_in(&fx.root.join("mate"), &["commit", "-qam", "no data rule"]);
        git_in(&fx.root.join("mate"), &["push", "-q", "origin", "main"]);
        fx.git(&["pull", "-q", "--ff-only", "origin", "main"]);
        fx.write("mine.txt", "agent\n");
    })
    .await;
    let a = store
        .checkpoints()
        .restore_previewed(&store, None, "sess-ov", ask(Some(t), None, true))
        .await
        .unwrap();
    assert_eq!(names(&a["delete"]), ["mine.txt"], "{a:#}");
    assert_eq!(fx.read("data/precious.txt").unwrap(), "users own\n");
}

#[tokio::test]
async fn a_file_past_the_merge_limit_stays_whole_and_is_listed() {
    let s = Shared::new();
    s.fx.write("big.txt", &numbered(1..=600, &[]));
    s.fx.git(&["add", "-A"]);
    s.fx.git(&["commit", "-qm", "big"]);
    s.fx.git(&["push", "-q", "origin", "main"]);
    let t = s
        .turn(|| {
            s.fx.git(&["switch", "-q", "-c", "feature"]);
            let mut text = numbered(1..=600, &[]);
            for n in 1..=110 {
                text = text.replace(&format!("line {}\n", n * 5), &format!("agent {n}\n"));
                s.fx.write("big.txt", &text);
                s.fx.git(&["commit", "-q", "-am", "agent"]);
            }
            s.fx.git(&["push", "-q", "origin", "feature"]);
            git_in(&s.mate, &["pull", "-q"]);
            git_in(&s.mate, &["merge", "-q", "--squash", "origin/feature"]);
            git_in(&s.mate, &["commit", "-q", "-m", "squashed"]);
            git_in(&s.mate, &["push", "-q", "origin", "main"]);
            s.teammate(&[("big.txt", Some(&format!("up\n{text}")))]);
            s.fx.git(&["switch", "-q", "main"]);
            s.fx.git(&["pull", "-q", "--ff-only"]);
        })
        .await;
    let a = s.restore(Some(t), None).await;
    let skipped: Vec<String> = skipped_reasons(&a).into_iter().map(|s| s.0).collect();
    assert_eq!(skipped, ["big.txt"], "{a:#}");
    assert_eq!(s.fx.read("big.txt").unwrap().matches("agent").count(), 110);
}

/// The teammate squashes `feature` into main.
fn squash(s: &Shared) {
    git_in(&s.mate, &["fetch", "-q", "origin"]);
    git_in(&s.mate, &["merge", "-q", "--squash", "origin/feature"]);
    git_in(&s.mate, &["commit", "-q", "-m", "squashed"]);
    git_in(&s.mate, &["push", "-q", "origin", "main"]);
}

#[tokio::test]
async fn a_rename_from_before_the_turn_stays() {
    let s = Shared::new();
    s.fx.git(&["switch", "-q", "-c", "feature"]);
    s.fx.git(&["mv", "shared.txt", "moved.txt"]);
    s.fx.git(&["commit", "-qm", "before the turn"]);
    s.fx.git(&["push", "-q", "origin", "feature"]);
    squash(&s);
    let t = s
        .turn(|| {
            s.fx.git(&["switch", "-q", "main"]);
            s.fx.git(&["pull", "-q", "--ff-only"]);
            s.fx.write("mine.txt", "agent\n");
        })
        .await;
    let a = s.restore(Some(t), None).await;
    assert_eq!(names(&a["delete"]), ["mine.txt"], "{a:#}");
    assert!(s.fx.read("moved.txt").is_some() && s.fx.read("shared.txt").is_none());
}

#[tokio::test]
async fn the_agents_own_rename_is_taken_back() {
    let s = Shared::new();
    let t = s
        .turn(|| {
            s.fx.git(&["mv", "shared.txt", "moved.txt"]);
            s.fx.git(&["commit", "-qm", "agent renames"]);
            s.fx.git(&["push", "-q", "origin", "main"]);
            s.teammate(&[("a.txt", Some("up\n"))]);
            s.fx.git(&["pull", "-q", "--ff-only"]);
        })
        .await;
    let a = s.restore(Some(t), None).await;
    assert_eq!(names(&a["delete"]), ["moved.txt"], "{a:#}");
    assert!(s.fx.read("shared.txt").is_some());
    assert_eq!(s.fx.read("a.txt").unwrap(), "up\n");
}

#[tokio::test]
async fn lines_the_agent_cut_are_listed_when_they_stay_cut() {
    let s = Shared::new();
    let cut = |s: &str| s.replace("line 14\nline 15\n", "");
    let t = s
        .turn(|| {
            s.fx.git(&["switch", "-q", "-c", "feature"]);
            s.fx.write("shared.txt", &cut(&numbered(1..=30, &[])));
            s.fx.git(&["commit", "-qam", "agent cuts"]);
            s.fx.git(&["push", "-q", "origin", "feature"]);
            squash(&s);
            s.teammate(&[(
                "shared.txt",
                Some(&cut(&numbered(1..=30, &[(16, "upstream")]))),
            )]);
            s.fx.git(&["switch", "-q", "main"]);
            s.fx.git(&["pull", "-q", "--ff-only"]);
        })
        .await;
    let a = s.restore(Some(t), None).await;
    let skipped: Vec<String> = skipped_reasons(&a).into_iter().map(|s| s.0).collect();
    assert_eq!(skipped, ["shared.txt"], "{a:#}");
}

#[tokio::test]
async fn a_shallow_clones_own_commits_stay() {
    let s = Shared::new();
    let url = format!("file://{}", s.fx.root.join("origin.git").display());
    let c = s.fx.root.join("shallow");
    git_in(
        &s.fx.root,
        &["clone", "-q", "--depth", "1", &url, "shallow"],
    );
    std::fs::write(c.join("before.txt"), "pre-turn commit\n").unwrap();
    git_in(&c, &["add", "-A"]);
    git_in(&c, &["commit", "-qm", "pre-turn"]);
    let (store, _conv) = session(&c, "sess-sh");
    let t = turn(&store, "sess-sh", || {
        s.teammate(&[("a.txt", Some("up\n"))]);
        s.teammate(&[("d.txt", Some("up\n"))]);
        git_in(&c, &["fetch", "-q", "--depth", "1"]);
        git_in(&c, &["reset", "-q", "--hard", "origin/main"]);
        git_in(&c, &["cherry-pick", "HEAD@{1}"]);
        std::fs::write(c.join("mine.txt"), "agent\n").unwrap();
    })
    .await;
    let a = store
        .checkpoints()
        .restore_previewed(&store, None, "sess-sh", ask(Some(t), None, true))
        .await
        .unwrap();
    assert_eq!(names(&a["delete"]), ["mine.txt"], "{a:#}");
    assert_eq!(std::fs::read_to_string(c.join("a.txt")).unwrap(), "up\n");
    assert!(c.join("before.txt").exists());
}

/// Renamed here before the turn, edited upstream under the old name: git
/// carries the edit over.
#[tokio::test]
async fn an_upstream_edit_to_a_file_renamed_here_stays() {
    for how in [&["--no-rebase", "--no-edit"][..], &["--rebase"][..]] {
        let s = Shared::new();
        s.fx.git(&["mv", "shared.txt", "moved.txt"]);
        s.fx.git(&["commit", "-qm", "before the turn"]);
        let t = s
            .turn(|| {
                s.teammate(&[("shared.txt", Some(&numbered(1..=30, &[(3, "upstream")])))]);
                s.fx.git(&[&["pull", "-q"], how].concat());
                let text = numbered(1..=30, &[(3, "upstream"), (20, "agent")]);
                s.fx.write("moved.txt", &text);
            })
            .await;
        let a = s.restore(Some(t), None).await;
        let text = numbered(1..=30, &[(3, "upstream")]);
        assert_eq!(s.fx.read("moved.txt").unwrap(), text, "{how:?}: {a:#}");
        assert_eq!(s.fx.read("shared.txt"), None);
    }
}

/// A first pull from a repository made on the host, README and all.
#[tokio::test]
async fn an_unrelated_history_pulled_in_takes_nothing_away() {
    let s = Shared::new();
    git_in(&s.mate, &["checkout", "-q", "--orphan", "fresh"]);
    git_in(&s.mate, &["rm", "-qrf", "."]);
    std::fs::write(s.mate.join("README.md"), "hosted\n").unwrap();
    git_in(&s.mate, &["add", "README.md"]);
    git_in(&s.mate, &["commit", "-qm", "hosted first"]);
    git_in(&s.mate, &["push", "-q", "origin", "fresh"]);
    let t = s
        .turn(|| {
            let pull = ["pull", "-q", "--no-rebase", "--no-edit"];
            let from = ["--allow-unrelated-histories", "origin", "fresh"];
            s.fx.git(&[&pull[..], &from[..]].concat());
            s.fx.write("mine.txt", "agent\n");
        })
        .await;
    let a = s.restore(Some(t), None).await;
    assert_eq!(names(&a["delete"]), ["mine.txt"], "{a:#}");
    assert_eq!(a["pulledFiles"], 1);
    assert_eq!(s.status(), "");
}
