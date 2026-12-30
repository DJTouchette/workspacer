//! Changes' Branch view: where Changes opens, what it asks for, the base
//! menu, and keeping the reader's place in a diff.
use super::*;
use crate::ui::workspace::review::Mode;
use wks_native::requests::{ContextRequest, WorkspaceRequest};

const CWD: &str = "/repo";
const BASE: &str = "5dfbc77a5dfbc77a5dfbc77a5dfbc77a5dfbc77a";
const START: &str = "9c41e02b9c41e02b9c41e02b9c41e02b9c41e02b";

struct Fixture {
    workspace: Entity<Workspace>,
    visual: VisualTestContext,
    commands: tokio::sync::mpsc::Receiver<Command>,
    number: u64,
    _updates: tokio::sync::watch::Sender<Arc<View>>,
}

/// A read Changes made: `status`, `branch <base>`, `diff <path>`,
/// `branch diff <commit> <path> <old> <untracked>`.
fn named(command: &Command) -> Option<String> {
    let Command::Request(ContextRequest::Workspace(request)) = command else {
        return None;
    };
    Some(match request {
        WorkspaceRequest::Changes { cwd } if cwd == CWD => "status".into(),
        WorkspaceRequest::BranchChanges { cwd, base } if cwd == CWD => {
            format!("branch {}", base.as_deref().unwrap_or("-"))
        }
        WorkspaceRequest::Diff {
            path,
            old_path: Some(old),
            ..
        } => format!("diff {path} {old}"),
        WorkspaceRequest::Diff { path, .. } => format!("diff {path}"),
        WorkspaceRequest::BranchDiff {
            commit,
            path,
            old_path,
            untracked,
            ..
        } => format!(
            "branch diff {} {path} {} {untracked}",
            &commit[..7],
            old_path.as_deref().unwrap_or("-")
        ),
        WorkspaceRequest::PrDraft { .. }
        | WorkspaceRequest::ReviewPrBranch { .. }
        | WorkspaceRequest::Fetch { .. } => return None,
        other => format!("{other:?}"),
    })
}

impl Fixture {
    /// Changes open on session `a`, on a hub that lists `methods`.
    fn open(cx: &mut TestAppContext, methods: Option<Vec<&str>>) -> Self {
        let (workspace, mut visual, commands, _updates) = fixture(cx);
        visual.simulate_resize(size(px(1400.), px(800.)));
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                let mut view = state("a");
                Arc::make_mut(&mut view.sessions.roster)[0].cwd = CWD.into();
                view.shell.methods =
                    methods.map(|m| Arc::new(m.into_iter().map(str::to_owned).collect()));
                this.update_view(Arc::new(view), window, cx);
            })
        });
        let mut this = Self {
            workspace,
            visual,
            commands,
            number: 0,
            _updates,
        };
        this.reads();
        this.show(Screen::Changes);
        this
    }

    fn show(&mut self, screen: Screen) {
        self.visual.update(|window, cx| {
            self.workspace
                .update(cx, |this, cx| this.open_feature(screen, window, cx))
        });
        self.visual.run_until_parked();
    }

    fn reads(&mut self) -> Vec<String> {
        effects(&mut self.commands)
            .iter()
            .filter_map(named)
            .collect()
    }

    fn answer(&mut self, request: WorkspaceRequest, value: serde_json::Value) {
        self.number += 1;
        request_state(
            &self.workspace,
            &mut self.visual,
            ContextRequest::Workspace(request),
            self.number,
            value,
        );
    }

    fn status(&mut self) {
        self.answer(
            WorkspaceRequest::Changes { cwd: CWD.into() },
            serde_json::json!({"branch": "fix", "ahead": 0, "behind": 0, "head": "abc", "root": CWD,
                "files": [{"path": "src/lib.rs", "staged": " ", "unstaged": "M"}]}),
        );
    }

    fn branch(&mut self, base: Option<&str>, ahead: u64) {
        let file = |path: &str, status: &str| {
            serde_json::json!({"path": path, "oldPath": null, "status": status, "added": 1,
                "deleted": 1, "uncommitted": false, "untracked": false})
        };
        let mut moved = file("src/new.rs", "R");
        moved["oldPath"] = "src/old.rs".into();
        let mut edited = file("src/lib.rs", "M");
        edited["uncommitted"] = true.into();
        let mut notes = file("notes.md", "?");
        notes["untracked"] = true.into();
        self.answer(
            WorkspaceRequest::BranchChanges {
                cwd: CWD.into(),
                base: base.map(str::to_owned),
            },
            serde_json::json!({
                "root": CWD, "branch": "fix", "head": "abc", "problem": null, "truncated": false,
                "base": {"name": "main", "ref": "refs/heads/main", "source": "closest",
                    "commit": BASE, "ahead": ahead},
                "bases": [
                    {"name": "origin/main", "ref": "refs/remotes/origin/main", "commit": BASE, "ahead": 4},
                    {"name": "main", "ref": "refs/heads/main", "commit": BASE, "ahead": ahead},
                    {"name": null, "ref": null, "commit": START, "ahead": 1},
                ],
                "files": [moved, edited, notes],
            }),
        );
    }

    fn mode(&self) -> Mode {
        self.workspace.read_with(&self.visual, |this, _| {
            assert_eq!(this.review.branch.opening, None);
            this.review.mode
        })
    }

    fn click(&mut self, selector: &'static str) {
        click(&mut self.visual, selector);
    }

    /// The base menu is open.
    fn menu(&self) -> bool {
        self.workspace
            .read_with(&self.visual, |this, _| this.review.branch.menu.is_some())
    }

    fn scrolled(&self) -> gpui::Pixels {
        self.workspace.read_with(&self.visual, |this, _| {
            this.review.scroll.0.borrow().base_handle.offset().y
        })
    }
}

#[gpui::test]
fn changes_opens_on_the_branch_when_it_has_commits_of_its_own(cx: &mut TestAppContext) {
    let mut f = Fixture::open(cx, Some(vec!["*"]));
    assert_eq!(f.reads(), ["status", "branch -"]);
    // Nothing is shown, or read, until the answer says which view it is.
    f.status();
    assert!(f.reads().is_empty());
    f.branch(None, 2);
    assert_eq!(f.mode(), Mode::Branch);
    // The file Changed would have shown is in the branch too.
    assert_eq!(f.reads(), ["branch diff 5dfbc77 src/lib.rs - false"]);
    assert!(
        f.visual
            .debug_bounds("review-uncommitted-src/lib.rs")
            .is_some()
    );
    // A rename is asked for by both names, an untracked file as one.
    f.click("review-branch-file-src/new.rs");
    assert_eq!(
        f.reads(),
        ["branch diff 5dfbc77 src/new.rs src/old.rs false"]
    );
    f.click("review-branch-file-notes.md");
    assert_eq!(f.reads(), ["branch diff 5dfbc77 notes.md - true"]);
    // Changed puts its own diff back.
    f.click("review-mode-changed");
    assert_eq!(f.reads(), ["diff src/lib.rs"]);
}

#[gpui::test]
fn changes_opens_on_uncommitted_work_otherwise_or_where_it_was_left(cx: &mut TestAppContext) {
    let mut f = Fixture::open(cx, Some(vec!["*"]));
    f.status();
    f.reads();
    f.branch(None, 0);
    assert_eq!(f.mode(), Mode::Changed);
    assert_eq!(f.reads(), ["diff src/lib.rs"]);
    // A picked view is where this folder opens from then on, whatever the
    // branch has.
    f.click("review-mode-branch");
    f.reads();
    f.show(Screen::History);
    f.reads();
    f.show(Screen::Changes);
    assert_eq!(f.mode(), Mode::Branch);
    assert_eq!(f.reads(), ["status", "branch -"]);
    f.branch(None, 0);
    assert_eq!(f.reads(), ["branch diff 5dfbc77 src/lib.rs - false"]);
}

#[gpui::test]
fn picking_a_view_while_changes_opens_settles_it(cx: &mut TestAppContext) {
    let mut f = Fixture::open(cx, Some(vec!["*"]));
    f.status();
    f.reads();
    f.click("review-mode-changed");
    assert_eq!(f.mode(), Mode::Changed);
    assert_eq!(f.reads(), ["diff src/lib.rs"]);
    f.branch(None, 2);
    assert_eq!(f.mode(), Mode::Changed);
    assert!(f.reads().is_empty());
}

#[gpui::test]
fn the_base_menu_compares_with_another_branch(cx: &mut TestAppContext) {
    let mut f = Fixture::open(cx, Some(vec!["*"]));
    f.status();
    f.branch(None, 2);
    f.reads();
    // Rows: Automatic, then the bases in the hub's order.
    f.click("review-base");
    assert!(f.menu());
    f.click("review-base-1");
    assert!(!f.menu());
    assert_eq!(f.reads(), ["branch refs/remotes/origin/main"]);
    // The old answer stays up, and later reads keep the pick.
    assert!(
        f.workspace
            .read_with(&f.visual, |this, _| this.branch_answer().is_some())
    );
    f.branch(Some("refs/remotes/origin/main"), 4);
    f.reads();
    f.click("changes-refresh");
    assert_eq!(f.reads(), ["status", "branch refs/remotes/origin/main"]);
    // Where the branch started is asked for by its commit.
    f.click("review-base");
    f.click("review-base-3");
    assert_eq!(f.reads(), [format!("branch {START}")]);
    // One that is not listed is typed.
    f.click("review-base");
    f.visual.simulate_input("release/2");
    f.visual.simulate_keystrokes("enter");
    f.visual.run_until_parked();
    assert_eq!(f.reads(), ["branch release/2"]);
    assert!(!f.menu());
    // Automatic hands the choice back, and Escape changes nothing.
    f.click("review-base");
    f.click("review-base-0");
    assert_eq!(f.reads(), ["branch -"]);
    f.click("review-base");
    f.visual.simulate_keystrokes("escape");
    f.visual.run_until_parked();
    assert!(!f.menu());
    assert!(f.reads().is_empty());
}

#[gpui::test]
fn an_open_pull_request_says_what_to_compare_with(cx: &mut TestAppContext) {
    let mut f = Fixture::open(cx, Some(vec!["*"]));
    f.status();
    f.branch(None, 2);
    f.reads();
    let pull = |f: &mut Fixture| {
        f.answer(
            WorkspaceRequest::ReviewPrBranch { cwd: CWD.into() },
            serde_json::json!({"detected": {"branch": "fix"}, "pullRequest": {"provider": "github",
                "url": "https://github.com/acme/app/pull/12", "repo": "acme/app", "number": 12,
                "title": "Fix", "state": "open", "sourceBranch": "fix", "targetBranch": "release"}}),
        )
    };
    pull(&mut f);
    assert_eq!(f.reads(), ["branch release"]);
    // This checkout never fetched it: the hub chooses again, once.
    f.answer(
        WorkspaceRequest::BranchChanges {
            cwd: CWD.into(),
            base: Some("release".into()),
        },
        serde_json::json!({"root": CWD, "branch": "fix", "base": null, "bases": [], "files": [],
            "problem": "Base release is neither on a remote nor local"}),
    );
    assert_eq!(f.reads(), ["branch -"]);
    f.branch(None, 2);
    pull(&mut f);
    assert!(!f.reads().iter().any(|r| r.starts_with("branch r")));
}

/// A diff of `lines` added lines.
fn long_diff(path: &str, lines: usize) -> serde_json::Value {
    let body: String = (0..lines).map(|n| format!("+line {n}\n")).collect();
    serde_json::json!({"diff": format!(
        "diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n@@ -0,0 +1,{lines} @@\n{body}")})
}

#[gpui::test]
fn reading_the_same_diff_again_keeps_the_readers_place(cx: &mut TestAppContext) {
    let mut f = Fixture::open(cx, Some(vec!["*"]));
    f.status();
    f.branch(None, 2);
    let diff = |path: &str, old: Option<&str>| WorkspaceRequest::BranchDiff {
        cwd: CWD.into(),
        commit: BASE.into(),
        path: path.into(),
        old_path: old.map(str::to_owned),
        untracked: false,
    };
    f.answer(diff("src/lib.rs", None), long_diff("src/lib.rs", 400));
    let at = f.visual.debug_bounds("review-diff").unwrap().center();
    f.visual.simulate_event(gpui::ScrollWheelEvent {
        position: at,
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-2000.))),
        ..Default::default()
    });
    f.visual.run_until_parked();
    let place = f.scrolled();
    assert!(place < px(-1000.), "{place:?}");
    // A turn ended: the branch is read again, and then the same file.
    f.reads();
    f.branch(None, 3);
    assert_eq!(f.reads(), ["branch diff 5dfbc77 src/lib.rs - false"]);
    f.visual.update(|window, _| window.refresh());
    f.visual.run_until_parked();
    assert_eq!(f.scrolled(), place);
    f.answer(diff("src/lib.rs", None), long_diff("src/lib.rs", 410));
    assert_eq!(f.scrolled(), place);
    // Another file starts at its top.
    f.click("review-branch-file-src/new.rs");
    f.answer(
        diff("src/new.rs", Some("src/old.rs")),
        long_diff("src/new.rs", 400),
    );
    assert_eq!(f.scrolled(), px(0.));
}

#[gpui::test]
fn a_hub_that_cannot_compare_branches_has_no_branch_view(cx: &mut TestAppContext) {
    let mut f = Fixture::open(cx, Some(vec!["git.status", "git.diff"]));
    assert_eq!(f.reads(), ["status"]);
    f.status();
    assert_eq!(f.mode(), Mode::Changed);
    assert_eq!(f.reads(), ["diff src/lib.rs"]);
    assert!(f.visual.debug_bounds("review-mode-branch").is_none());
}

#[gpui::test]
fn an_owner_of_an_older_hub_falls_back_to_changed(cx: &mut TestAppContext) {
    // An owner may call everything, so only asking tells.
    let mut f = Fixture::open(cx, None);
    f.status();
    f.reads();
    f.visual.update(|window, cx| {
        f.workspace.update(cx, |this, cx| {
            let mut view = (*this.view).clone();
            view.put_request(wks_native::requests::RequestState {
                request: ContextRequest::Workspace(WorkspaceRequest::BranchChanges {
                    cwd: CWD.into(),
                    base: None,
                }),
                number: 9,
                loading: false,
                error: Some("no provider for git.branchChanges".into()),
                value: Arc::default(),
            });
            this.update_view(Arc::new(view), window, cx);
        })
    });
    f.visual.run_until_parked();
    assert_eq!(f.mode(), Mode::Changed);
    assert_eq!(f.reads(), ["diff src/lib.rs"]);
    f.click("changes-refresh");
    assert_eq!(f.reads(), ["status"]);
}

#[gpui::test]
fn a_new_connection_reads_the_review_again(cx: &mut TestAppContext) {
    let mut f = Fixture::open(cx, Some(vec!["*"]));
    f.reads();
    // The connection came back before the folder was answered: what was being
    // read went with the old one.
    f.visual.update(|window, cx| {
        f.workspace.update(cx, |this, cx| {
            let mut view = (*this.view).clone();
            view.shell.connected = true;
            view.shell.connection += 1;
            view.workspace.changes = Default::default();
            view.workspace.branch_changes = Default::default();
            view.workspace.diff = Default::default();
            this.update_view(Arc::new(view), window, cx);
        })
    });
    f.visual.run_until_parked();
    assert_eq!(f.reads(), ["status", "branch -"]);
    f.branch(None, 2);
    assert_eq!(f.mode(), Mode::Branch);
    assert_eq!(
        f.reads(),
        ["branch diff 5dfbc77 src/new.rs src/old.rs false"]
    );
}

/// Changes left open while a phone or an agent works in its folder looks at
/// it now and then, and reads the rest only when it has moved.
#[gpui::test]
fn changes_left_open_follow_what_others_do(cx: &mut TestAppContext) {
    use crate::ui::workspace::review::watch::{BEHIND, EVERY};
    let mut f = Fixture::open(cx, None);
    f.workspace
        .update(&mut f.visual, |this, _| this.demo = false);
    f.status();
    f.branch(None, 0);
    f.reads();
    let notice = |f: &mut Fixture| {
        f.workspace
            .update(&mut f.visual, |this, _| this.extras.notice.to_string())
    };
    f.workspace.update(&mut f.visual, |this, _| {
        this.extras.notice = "Committed abc.".into();
    });
    let wait = |f: &mut Fixture, times: u32| {
        for _ in 0..times {
            f.visual.executor().advance_clock(EVERY);
            f.visual.run_until_parked();
        }
    };

    wait(&mut f, BEHIND);
    assert!(f.reads().iter().any(|read| read == "status"));
    f.status();
    assert_eq!(f.reads(), Vec::<String>::new(), "nothing moved");
    assert_eq!(notice(&mut f), "Committed abc.");

    // Nothing on the page says so while it looks, and a failure passes.
    let stage_at = |f: &mut Fixture| {
        f.visual.update(|window, _| {
            window.clear_debug_bounds();
            window.refresh();
        });
        f.visual.run_until_parked();
        f.visual.debug_bounds("review-stage-src/lib.rs")
    };
    let under_way = |f: &mut Fixture, loading: bool, error: Option<&str>| {
        f.number += 1;
        let number = f.number;
        f.visual.update(|window, cx| {
            f.workspace.update(cx, |this, cx| {
                let mut view = (*this.view).clone();
                let value = this.view.workspace.changes.value.clone();
                view.put_request(wks_native::requests::RequestState {
                    request: ContextRequest::Workspace(WorkspaceRequest::Changes {
                        cwd: CWD.into(),
                    }),
                    number,
                    loading,
                    error: error.map(Into::into),
                    value: Arc::new(serde_json::Value::Null),
                });
                view.workspace.changes.value = value;
                this.update_view(Arc::new(view), window, cx);
            })
        });
        f.visual.run_until_parked();
    };
    let still = stage_at(&mut f);
    assert!(still.is_some());
    wait(&mut f, BEHIND);
    under_way(&mut f, true, None);
    assert_eq!(stage_at(&mut f), still, "the list stays where it is");
    under_way(&mut f, false, Some("the hub is busy"));
    let failed = stage_at(&mut f);
    f.reads();
    wait(&mut f, BEHIND);
    assert!(f.reads().iter().any(|read| read == "status"), "asked again");
    under_way(&mut f, true, None);
    assert_eq!(stage_at(&mut f), failed, "the failure is still said");
    f.status();
    f.reads();

    // A file is staged elsewhere: no commit came or went.
    f.click("review-mode-commits");
    f.reads();
    let logs = |f: &mut Fixture| f.reads().iter().any(|read| read.starts_with("Log"));
    let staged = |head: &str| {
        serde_json::json!({"branch": "fix", "ahead": 0, "behind": 0, "head": head, "root": CWD,
            "files": [{"path": "src/lib.rs", "staged": "M", "unstaged": " "}]})
    };
    let status = || WorkspaceRequest::Changes { cwd: CWD.into() };
    wait(&mut f, BEHIND);
    f.answer(status(), staged("abc"));
    assert!(!logs(&mut f), "the commits stay on screen");
    wait(&mut f, BEHIND);
    f.answer(status(), staged("bcd"));
    assert!(logs(&mut f));
    f.click("review-mode-changed");
    f.status();
    f.reads();
    f.workspace.update(&mut f.visual, |this, _| {
        this.extras.notice = "Committed abc.".into();
    });

    // Committed and pushed from the phone.
    wait(&mut f, BEHIND);
    assert!(f.reads().iter().all(|read| read == "status"));
    f.answer(
        WorkspaceRequest::Changes { cwd: CWD.into() },
        serde_json::json!({"branch": "fix", "upstream": "origin/fix", "ahead": 0, "behind": 0,
            "head": "def", "root": CWD,
            "files": [{"path": "src/more.rs", "staged": " ", "unstaged": "M"}]}),
    );
    let read = f.reads();
    assert!(read.contains(&"branch -".into()), "{read:?}");
    assert!(read.contains(&"diff src/more.rs".into()), "{read:?}");
    assert!(
        stage_at(&mut f).is_none(),
        "the committed file is no longer listed"
    );
    assert_eq!(notice(&mut f), "Committed abc.");

    // Nothing left to list: not known while it cannot be read, and known
    // again once a look answers the same.
    let empty = || {
        serde_json::json!({"branch": "fix", "ahead": 0, "behind": 0, "head": "def", "root": CWD,
            "files": []})
    };
    let says = |f: &Fixture| {
        f.workspace
            .read_with(&f.visual, |this, _| this.no_changes_text())
    };
    f.answer(status(), empty());
    assert_eq!(says(&f), "No uncommitted changes.");
    under_way(&mut f, false, Some("the hub is busy"));
    assert_eq!(says(&f), "The changes could not be read.");
    wait(&mut f, BEHIND);
    under_way(&mut f, true, None);
    assert_eq!(says(&f), "The changes could not be read.");
    f.answer(status(), empty());
    assert_eq!(says(&f), "No uncommitted changes.");

    // Not while something else is on screen.
    f.show(Screen::Conversation);
    f.reads();
    wait(&mut f, BEHIND * 2);
    assert!(!f.reads().iter().any(|read| read == "status"));
}
