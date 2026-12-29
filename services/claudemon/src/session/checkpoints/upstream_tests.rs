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
            s.fx.git(&["merge", "-q", "--ff-only", &tip]);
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
