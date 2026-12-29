//! Staging, unstaging and discarding lines from Changes' uncommitted diffs,
//! and taking a discard back.
use super::*;
use gpui::Modifiers;
use wks_native::{
    requests::{ContextRequest, RequestState, WorkspaceRequest},
    workspace::requests::{GitAction, LinesAction},
};

const CWD: &str = "/repo";
const FILE: &str = "src/lib.rs";
/// Rows 3 and 9 are its hunks' headings.
const DIFF: &str = "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n\
     @@ -1,3 +1,3 @@\n keep\n-old\r\n+new\r\n keep\n\\ No newline\n@@ -40 +40,2 @@ fn x\n end\n+more\n";

struct Fixture {
    workspace: Entity<Workspace>,
    visual: VisualTestContext,
    commands: tokio::sync::mpsc::Receiver<Command>,
    number: u64,
    _updates: tokio::sync::watch::Sender<Arc<View>>,
}

impl Fixture {
    fn open(cx: &mut TestAppContext) -> Self {
        let (workspace, mut visual, commands, _updates) = fixture(cx);
        visual.simulate_resize(size(px(1400.), px(800.)));
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                let mut view = before_branch_review(state("a"));
                Arc::make_mut(&mut view.sessions.roster)[0].cwd = CWD.into();
                this.update_view(Arc::new(view), window, cx);
                this.open_feature(Screen::Changes, window, cx);
            })
        });
        visual.run_until_parked();
        let mut this = Self {
            workspace,
            visual,
            commands,
            number: 0,
            _updates,
        };
        this.status("M");
        this.diff(false, serde_json::json!({ "diff": DIFF }));
        this.sent();
        this
    }

    fn settle(&mut self, request: WorkspaceRequest, answer: Result<serde_json::Value, &str>) {
        self.number += 1;
        let state = RequestState {
            request: ContextRequest::Workspace(request),
            number: self.number,
            loading: false,
            error: answer.as_ref().err().map(|e| e.to_string()),
            value: Arc::new(answer.unwrap_or_default()),
        };
        self.update(|view| view.put_request(state));
    }

    fn update(&mut self, change: impl FnOnce(&mut View)) {
        self.visual.update(|window, cx| {
            self.workspace.update(cx, |this, cx| {
                let mut view = (*this.view).clone();
                change(&mut view);
                this.update_view(Arc::new(view), window, cx);
            })
        });
        self.redraw();
    }

    fn redraw(&mut self) {
        self.visual.update(|window, _| {
            window.clear_debug_bounds();
            window.refresh();
        });
        self.visual.run_until_parked();
    }

    fn status(&mut self, unstaged: &str) {
        self.settle(
            WorkspaceRequest::Changes { cwd: CWD.into() },
            Ok(serde_json::json!({"branch": "main", "root": CWD, "files": [
                {"path": FILE, "staged": "M", "unstaged": unstaged}]})),
        );
    }

    fn diff(&mut self, staged: bool, answer: serde_json::Value) {
        self.settle(
            WorkspaceRequest::Diff {
                cwd: CWD.into(),
                path: FILE.into(),
                old_path: None,
                staged,
                untracked: false,
            },
            Ok(answer),
        );
    }

    fn shown(&mut self, selector: &'static str) -> bool {
        self.redraw();
        self.visual.debug_bounds(selector).is_some()
    }

    fn click(&mut self, selector: &str, modifiers: Modifiers) {
        self.redraw();
        let at = bounds_of(&mut self.visual, selector).center();
        self.visual.simulate_click(at, modifiers);
        self.redraw();
    }

    fn press(&mut self, selector: &str) {
        self.click(selector, Modifiers::default());
    }

    fn pick(&mut self, from: usize, to: usize) {
        self.press(&format!("diff-line-{from}"));
        if to != from {
            self.click(&format!("diff-line-{to}"), Modifiers::shift());
        }
    }

    fn sent(&mut self) -> Vec<WorkspaceRequest> {
        effects(&mut self.commands)
            .into_iter()
            .filter_map(|command| match command {
                Command::Request(ContextRequest::Workspace(request)) => Some(request),
                _ => None,
            })
            .collect()
    }

    /// The one git write sent, and nothing else.
    fn write(&mut self) -> GitAction {
        match self.sent().as_slice() {
            [WorkspaceRequest::Git(action)] => action.clone(),
            other => panic!("expected one git write, got {other:?}"),
        }
    }

    /// What was asked for lines: the action and the lines' numbers. The diff
    /// goes back exactly as it came.
    fn lines(&mut self) -> (LinesAction, Vec<usize>, GitAction) {
        let write = self.write();
        let GitAction::Lines {
            cwd,
            path,
            action,
            diff,
            lines,
            ..
        } = &write
        else {
            panic!("{write:?}");
        };
        assert_eq!((cwd.as_str(), path.as_str()), (CWD, FILE));
        assert_eq!(diff.text, DIFF);
        (*action, lines.clone(), write)
    }

    /// Discard the second hunk, answered with `undo`.
    fn discard(&mut self, undo: Option<&str>) {
        self.press("diff-hunk-discard-9");
        let (action, lines, write) = self.lines();
        assert_eq!((action, lines), (LinesAction::Discard, vec![11]));
        self.settle(
            WorkspaceRequest::Git(write),
            Ok(serde_json::json!({"ok": true, "undo": undo})),
        );
        self.sent();
    }
}

#[gpui::test]
fn picked_lines_are_staged_and_the_page_reads_again(cx: &mut TestAppContext) {
    let mut f = Fixture::open(cx);
    // Context alone is nothing to stage.
    f.pick(4, 4);
    assert!(f.shown("diff-pick") && !f.shown("diff-pick-stage"));
    f.pick(4, 6);
    assert!(f.shown("diff-pick-discard") && !f.shown("diff-pick-unstage"));
    f.press("diff-pick-stage");
    assert!(!f.shown("diff-pick"), "the lines are let go");
    let (action, lines, write) = f.lines();
    assert_eq!((action, lines), (LinesAction::Stage, vec![5, 6]));

    // One at a time.
    f.number += 1;
    let state = RequestState {
        request: ContextRequest::Workspace(WorkspaceRequest::Git(write.clone())),
        number: f.number,
        loading: true,
        error: None,
        value: Arc::default(),
    };
    f.update(|view| view.put_request(state));
    f.press("diff-hunk-stage-3");
    f.press("diff-hunk-discard-9");
    assert!(f.sent().is_empty());

    f.settle(
        WorkspaceRequest::Git(write),
        Ok(serde_json::json!({"ok": true})),
    );
    assert!(matches!(
        f.sent().as_slice(),
        [WorkspaceRequest::Changes { .. }]
    ));
    f.status("M");
    assert!(matches!(
        f.sent().as_slice(),
        [WorkspaceRequest::Diff { staged: false, .. }]
    ));
    assert!(!f.shown("review-discarded"));
}

#[gpui::test]
fn a_whole_hunk_goes_from_its_heading(cx: &mut TestAppContext) {
    let mut f = Fixture::open(cx);
    f.press("diff-hunk-stage-3");
    let (action, lines, _) = f.lines();
    assert_eq!((action, lines), (LinesAction::Stage, vec![5, 6]));
    // What is staged is unstaged.
    f.diff(true, serde_json::json!({ "diff": DIFF }));
    assert!(!f.shown("diff-hunk-stage-9") && !f.shown("diff-hunk-discard-9"));
    f.press("diff-hunk-unstage-9");
    let (action, lines, _) = f.lines();
    assert_eq!((action, lines), (LinesAction::Unstage, vec![11]));
    f.pick(6, 6);
    assert!(!f.shown("diff-pick-stage") && !f.shown("diff-pick-discard"));
    f.press("diff-pick-unstage");
    let (action, lines, _) = f.lines();
    assert_eq!((action, lines), (LinesAction::Unstage, vec![6]));
}

#[gpui::test]
fn discards_are_taken_back_last_one_first(cx: &mut TestAppContext) {
    let mut f = Fixture::open(cx);
    f.discard(Some("one"));
    f.discard(Some("two"));
    // It outlives the reads that follow.
    f.status("M");
    f.diff(false, serde_json::json!({ "diff": DIFF }));
    f.sent();
    for undo in ["two", "one"] {
        assert!(f.shown("review-discarded"));
        f.press("review-discard-undo");
        let write = f.write();
        assert_eq!(
            write,
            GitAction::UndoDiscard {
                cwd: CWD.into(),
                path: FILE.into(),
                undo: undo.into()
            }
        );
        f.settle(
            WorkspaceRequest::Git(write),
            Ok(serde_json::json!({"ok": true})),
        );
        assert!(matches!(
            f.sent().as_slice(),
            [WorkspaceRequest::Changes { .. }]
        ));
    }
    assert!(!f.shown("review-discarded"));

    // The file changed since: said, and still on offer. Gone: not any more.
    f.discard(Some("three"));
    for (error, offered) in [
        (
            "src/lib.rs changed since the discard, so it was left as it is.",
            true,
        ),
        (
            "This discard can no longer be undone here: it was undone already.",
            false,
        ),
    ] {
        f.press("review-discard-undo");
        let write = f.write();
        f.settle(WorkspaceRequest::Git(write), Err(error));
        f.sent();
        assert_eq!(f.shown("review-discarded"), offered);
    }

    f.discard(None);
    assert!(f.shown("review-discarded") && !f.shown("review-discard-undo"));
    f.press("review-discard-dismiss");
    assert!(!f.shown("review-discarded"));
}

#[gpui::test]
fn a_discard_that_cannot_be_undone_hides_no_other(cx: &mut TestAppContext) {
    let mut f = Fixture::open(cx);
    let discarded = |f: &mut Fixture, path: &str, undo: Option<&str>| {
        f.settle(
            WorkspaceRequest::Git(GitAction::Discard {
                cwd: CWD.into(),
                path: path.into(),
            }),
            Ok(serde_json::json!({"ok": true, "undo": undo})),
        );
        f.sent();
    };
    let press_undo = |f: &mut Fixture, button: &str| {
        f.press(button);
        match f.write() {
            GitAction::UndoDiscard { path, undo, .. } => (path, undo),
            other => panic!("{other:?}"),
        }
    };
    discarded(&mut f, "a.txt", Some("a1"));
    discarded(&mut f, "b.txt", Some("b1"));
    assert!(!f.shown("review-discarded-older"), "one at a time");
    discarded(&mut f, "b.txt", Some("b2"));

    // The last one is refused: b.txt's older one would be too, a.txt's not.
    let (path, undo) = press_undo(&mut f, "review-discard-undo");
    assert_eq!((path.as_str(), undo.as_str()), ("b.txt", "b2"));
    f.settle(
        WorkspaceRequest::Git(GitAction::UndoDiscard {
            cwd: CWD.into(),
            path,
            undo,
        }),
        Err("b.txt changed since the discard, so it was left as it is."),
    );
    f.sent();
    assert_eq!(press_undo(&mut f, "review-discard-undo").1, "b2");
    assert_eq!(press_undo(&mut f, "review-discard-undo-older").1, "a1");

    // Nothing was kept of this one, on top of both.
    discarded(&mut f, "huge.bin", None);
    assert!(!f.shown("review-discard-undo"));
    assert_eq!(press_undo(&mut f, "review-discard-undo-older").1, "a1");

    // Dismiss lets go of its own card and no other.
    f.press("review-discard-dismiss");
    assert_eq!(press_undo(&mut f, "review-discard-undo").1, "b2");
    f.press("review-discard-dismiss");
    assert_eq!(press_undo(&mut f, "review-discard-undo").1, "b1");
    assert!(!f.shown("review-discarded-older"));
    f.press("review-discard-dismiss");
    assert_eq!(press_undo(&mut f, "review-discard-undo").1, "a1");
    f.press("review-discard-dismiss");
    assert!(!f.shown("review-discarded"));
}

#[gpui::test]
fn a_whole_files_discard_still_asks_and_can_be_undone(cx: &mut TestAppContext) {
    let mut f = Fixture::open(cx);
    f.press("review-discard");
    assert!(f.sent().is_empty());
    f.press("review-discard-confirm");
    let write = f.write();
    assert!(matches!(write, GitAction::Discard { .. }));
    f.settle(
        WorkspaceRequest::Git(write),
        Ok(serde_json::json!({"ok": true, "undo": "whole"})),
    );
    f.sent();
    f.press("review-discard-undo");
    assert!(matches!(f.write(), GitAction::UndoDiscard { undo, .. } if undo == "whole"));
}

#[gpui::test]
fn a_refusal_is_shown_and_the_diff_read_again(cx: &mut TestAppContext) {
    let mut f = Fixture::open(cx);
    f.press("diff-hunk-discard-3");
    let (_, _, write) = f.lines();
    let refusal = "The file changed since this diff was read. Load the diff again.";
    f.settle(WorkspaceRequest::Git(write), Err(refusal));
    f.workspace.read_with(&f.visual, |this, _| {
        let shown = this.view.status("git-action").and_then(|s| s.error);
        assert_eq!(shown, Some(refusal));
    });
    assert!(!f.shown("review-discarded"));
    assert!(matches!(
        f.sent().as_slice(),
        [WorkspaceRequest::Changes { .. }]
    ));
    f.status("M");
    assert!(matches!(
        f.sent().as_slice(),
        [WorkspaceRequest::Diff { .. }]
    ));
}

#[gpui::test]
fn only_whole_uncommitted_diffs_on_a_hub_that_can(cx: &mut TestAppContext) {
    let mut f = Fixture::open(cx);
    // Only the start of the diff was sent.
    f.diff(false, serde_json::json!({"diff": DIFF, "truncated": true}));
    assert!(!f.shown("diff-hunk-stage-3"));
    // Its lines are gone with the file.
    let gone =
        "diff --git a/x b/x\ndeleted file mode 100644\n--- a/x\n+++ /dev/null\n@@ -1 +0,0 @@\n-a\n";
    f.diff(false, serde_json::json!({ "diff": gone }));
    assert!(f.shown("diff-hunk-stage-4") && !f.shown("diff-hunk-discard-4"));

    // A connection that may not, and a hub that turns out not to know it.
    f.diff(false, serde_json::json!({ "diff": DIFF }));
    f.update(|view| view.shell.methods = Some(Arc::new(vec!["git.diff".into()])));
    assert!(!f.shown("diff-hunk-stage-3"));
    f.update(|view| view.shell.methods = None);
    f.press("diff-hunk-stage-3");
    let write = f.write();
    f.settle(
        WorkspaceRequest::Git(write),
        Err("no provider for git.applyLines"),
    );
    assert!(!f.shown("diff-hunk-stage-3"));
    f.pick(5, 6);
    assert!(f.shown("diff-pick") && !f.shown("diff-pick-stage"));
    // The next connection may be another hub.
    f.update(|view| view.shell.connection += 1);
    f.sent();

    // A commit's lines are not to be changed.
    let hash = "1a2b3c4";
    f.visual.update(|window, cx| {
        f.workspace
            .update(cx, |this, cx| this.open_commit(hash, window, cx))
    });
    f.settle(
        WorkspaceRequest::CommitDiff {
            cwd: CWD.into(),
            hash: hash.into(),
        },
        Ok(serde_json::json!({ "diff": DIFF })),
    );
    assert!(f.shown("review-diff") && !f.shown("diff-hunk-stage-3"));
    f.pick(5, 6);
    assert!(f.shown("diff-pick") && !f.shown("diff-pick-stage"));
}
