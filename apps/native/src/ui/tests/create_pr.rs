//! Review's Create pull request: the draft and lookup it asks for, the
//! form, and what it hides.
use super::*;
use crate::ui::workspace::review::PrOffer;
use wks_native::workspace::requests::PrCreate;

const CWD: &str = "/repo";

/// Review open on session `a`, working in [`CWD`], with `methods` (None:
/// a hub that does not list them).
fn review(
    cx: &mut TestAppContext,
    methods: Option<Vec<&str>>,
) -> (
    Entity<Workspace>,
    VisualTestContext,
    tokio::sync::mpsc::Receiver<Command>,
    tokio::sync::watch::Sender<Arc<View>>,
) {
    let (workspace, mut visual, mut commands, updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(800.)));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = before_branch_review(state("a"));
            Arc::make_mut(&mut view.sessions.roster)[0].cwd = CWD.into();
            view.shell.methods =
                methods.map(|m| Arc::new(m.into_iter().map(str::to_owned).collect()));
            this.update_view(Arc::new(view), window, cx);
            this.open_feature(Screen::Changes, window, cx);
        })
    });
    visual.run_until_parked();
    effects(&mut commands);
    (workspace, visual, commands, updates)
}

fn status(
    workspace: &Entity<Workspace>,
    visual: &mut VisualTestContext,
    number: u64,
    branch: &str,
    upstream: Option<&str>,
    head: &str,
) {
    request_state(
        workspace,
        visual,
        ContextRequest::Workspace(WorkspaceRequest::Changes { cwd: CWD.into() }),
        number,
        serde_json::json!({"branch": branch, "upstream": upstream, "ahead": 0, "behind": 0,
            "head": head, "root": CWD, "files": []}),
    );
}

/// The draft and lookup reads among `commands`, in order.
fn proposal_reads(commands: &[Command]) -> Vec<&'static str> {
    commands
        .iter()
        .filter_map(|c| match c {
            Command::Request(ContextRequest::Workspace(WorkspaceRequest::PrDraft { cwd }))
                if cwd == CWD =>
            {
                Some("draft")
            }
            Command::Request(ContextRequest::Workspace(WorkspaceRequest::ReviewPrBranch {
                cwd,
            })) if cwd == CWD => Some("lookup"),
            _ => None,
        })
        .collect()
}

fn lookup(
    workspace: &Entity<Workspace>,
    visual: &mut VisualTestContext,
    number: u64,
    branch: &str,
    pull_request: serde_json::Value,
) {
    request_state(
        workspace,
        visual,
        ContextRequest::Workspace(WorkspaceRequest::ReviewPrBranch { cwd: CWD.into() }),
        number,
        serde_json::json!({"pullRequest": pull_request, "detected": {"branch": branch}}),
    );
}

fn draft(
    workspace: &Entity<Workspace>,
    visual: &mut VisualTestContext,
    number: u64,
    reply: serde_json::Value,
) {
    request_state(
        workspace,
        visual,
        ContextRequest::Workspace(WorkspaceRequest::PrDraft { cwd: CWD.into() }),
        number,
        reply,
    );
}

fn login_draft() -> serde_json::Value {
    serde_json::json!({"branch": "feature/login", "base": "main", "defaultBranch": "main",
        "remote": "origin", "ahead": 2, "problem": null, "title": "Add login page",
        "body": "Adds the login page.", "generated": false})
}

fn pull_request(number: u64, state: &str) -> serde_json::Value {
    serde_json::json!({"provider": "github", "url": format!("https://github.com/o/r/pull/{number}"),
        "repo": "o/r", "number": number, "title": "Add the login page", "state": state,
        "sourceBranch": "feature/login", "targetBranch": "main", "author": "me"})
}

fn offer(workspace: &Entity<Workspace>, visual: &VisualTestContext) -> Option<PrOffer> {
    workspace.read_with(visual, |this, _| this.pr_offer())
}

#[gpui::test]
fn review_opens_a_pull_request_for_the_branch(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = review(cx, None);
    // Room for the whole form in any system's font.
    visual.simulate_resize(size(px(1400.), px(1100.)));
    // The branch is asked about once per checkout state, not per file
    // count: the same branch, upstream and commit ask nothing new.
    status(&workspace, &mut visual, 1, "feature/login", None, "abc1");
    assert_eq!(proposal_reads(&effects(&mut commands)), ["draft", "lookup"]);
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Workspace(WorkspaceRequest::Changes { cwd: CWD.into() }),
        2,
        serde_json::json!({"branch": "feature/login", "ahead": 0, "behind": 0, "head": "abc1",
            "root": CWD, "files": [{"path": "src/lib.rs", "staged": " ", "unstaged": "M"}]}),
    );
    assert!(proposal_reads(&effects(&mut commands)).is_empty());
    assert_eq!(offer(&workspace, &visual), None, "nothing until the draft");
    lookup(
        &workspace,
        &mut visual,
        3,
        "feature/login",
        serde_json::Value::Null,
    );
    draft(&workspace, &mut visual, 4, login_draft());
    assert_eq!(offer(&workspace, &visual), Some(PrOffer::Create));
    click(&mut visual, "review-create-pr");
    // The form takes the diff's place, filled from the draft; the base is
    // the default branch until changed.
    assert!(visual.debug_bounds("review-pr-form").is_some());
    workspace.read_with(&visual, |this, cx| {
        assert_eq!(
            this.extras.pr_title.read(cx).value().as_ref(),
            "Add login page"
        );
        assert_eq!(
            this.extras.pr_body.read(cx).value().as_ref(),
            "Adds the login page."
        );
        assert_eq!(this.extras.pr_base.read(cx).value().as_ref(), "");
        assert!(!this.review.pr.draft);
    });
    // No upstream yet: the hub publishes the branch first, and says so.
    assert!(visual.debug_bounds("review-pr-publish").is_some());
    click(&mut visual, "review-pr-draft");
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.extras
                .pr_title
                .update(cx, |i, cx| i.set_value("Add the login page", window, cx));
        })
    });
    click(&mut visual, "review-pr-submit");
    let sent = match effects(&mut commands).as_slice() {
        [Command::Request(ContextRequest::Workspace(WorkspaceRequest::PrCreate(create)))] => {
            create.clone()
        }
        other => panic!("expected one create, got {} commands", other.len()),
    };
    assert_eq!(
        sent,
        PrCreate {
            cwd: CWD.into(),
            branch: "feature/login".into(),
            title: "Add the login page".into(),
            body: "Adds the login page.".into(),
            base: None,
            draft: true,
            // The selected session works here, so it is linked.
            session: Some("a".into()),
        }
    );
    assert_eq!(
        sent.params(),
        serde_json::json!({"cwd": CWD, "title": "Add the login page",
            "body": "Adds the login page.", "draft": true, "sessionId": "a",
            "branch": "feature/login"})
    );
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Workspace(WorkspaceRequest::PrCreate(sent)),
        5,
        serde_json::json!({"created": true, "number": 12,
            "url": "https://github.com/o/r/pull/12", "state": "draft",
            "pullRequest": pull_request(12, "draft"), "published": true, "pushed": true}),
    );
    // The status is re-read (the branch is now published), the form
    // closes and the header opens the new pull request.
    assert!(matches!(effects(&mut commands).as_slice(),
        [Command::Request(ContextRequest::Workspace(WorkspaceRequest::Changes { cwd }))] if cwd == CWD));
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.extras.notice, "Opened pull request #12.");
        assert!(!this.pr_form_open());
    });
    assert!(matches!(offer(&workspace, &visual), Some(PrOffer::Open(link)) if link.number == 12));
    assert!(visual.debug_bounds("review-open-pr").is_some());
    // The published branch reads differently, so both are asked again;
    // the notice stays while they run.
    status(
        &workspace,
        &mut visual,
        6,
        "feature/login",
        Some("origin/feature/login"),
        "abc1",
    );
    assert_eq!(proposal_reads(&effects(&mut commands)), ["draft", "lookup"]);
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.extras.notice, "Opened pull request #12.")
    });
    // A fresh lookup wins over what the create remembered.
    lookup(
        &workspace,
        &mut visual,
        7,
        "feature/login",
        pull_request(12, "open"),
    );
    assert!(
        matches!(offer(&workspace, &visual), Some(PrOffer::Open(link)) if link.state == "open")
    );
}

#[gpui::test]
fn a_failed_create_keeps_the_form(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = review(cx, None);
    status(&workspace, &mut visual, 1, "feature/login", None, "abc1");
    effects(&mut commands);
    lookup(
        &workspace,
        &mut visual,
        2,
        "feature/login",
        serde_json::Value::Null,
    );
    draft(&workspace, &mut visual, 3, login_draft());
    click(&mut visual, "review-create-pr");
    // An empty title is never sent.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.extras
                .pr_title
                .update(cx, |i, cx| i.set_value("  ", window, cx));
        })
    });
    click(&mut visual, "review-pr-submit");
    assert!(effects(&mut commands).is_empty());
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.extras.notice, "Write a title first.")
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.extras
                .pr_title
                .update(cx, |i, cx| i.set_value("Add login", window, cx));
            this.extras
                .pr_base
                .update(cx, |i, cx| i.set_value(" develop ", window, cx));
        })
    });
    click(&mut visual, "review-pr-submit");
    let sent = match effects(&mut commands).as_slice() {
        [Command::Request(ContextRequest::Workspace(WorkspaceRequest::PrCreate(create)))] => {
            create.clone()
        }
        other => panic!("expected one create, got {} commands", other.len()),
    };
    assert_eq!(sent.base.as_deref(), Some("develop"));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = (*this.view).clone();
            view.put_request(RequestState {
                request: ContextRequest::Workspace(WorkspaceRequest::PrCreate(sent)),
                number: 4,
                loading: false,
                error: Some("GitHub: Base branch was modified".into()),
                value: Arc::new(serde_json::Value::Null),
            });
            this.update_view(Arc::new(view), window, cx);
        })
    });
    visual.run_until_parked();
    assert!(effects(&mut commands).is_empty(), "nothing is re-read");
    workspace.read_with(&visual, |this, _| assert!(this.pr_form_open()));
    click(&mut visual, "review-pr-cancel");
    workspace.read_with(&visual, |this, _| assert!(!this.pr_form_open()));
}

#[gpui::test]
fn an_open_pull_request_for_the_branch_is_offered_instead(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = review(cx, None);
    status(
        &workspace,
        &mut visual,
        1,
        "feature/login",
        Some("origin/feature/login"),
        "abc1",
    );
    effects(&mut commands);
    draft(&workspace, &mut visual, 2, login_draft());
    lookup(
        &workspace,
        &mut visual,
        3,
        "feature/login",
        pull_request(7, "open"),
    );
    assert!(matches!(offer(&workspace, &visual), Some(PrOffer::Open(link)) if link.number == 7));
    assert!(visual.debug_bounds("review-open-pr").is_some());
    // State, not missing bounds: gpui keeps an earlier frame's debug bounds.
    assert!(!workspace.read_with(&visual, |this, _| this.pr_form_open()));
}

#[gpui::test]
fn nothing_is_asked_or_offered_without_pr_create(cx: &mut TestAppContext) {
    // The reads themselves are allowed; creating is not, so nothing about
    // proposing is asked or shown.
    let (workspace, mut visual, mut commands, _updates) = review(
        cx,
        Some(vec![
            "git.status",
            "git.diff",
            "pr.draft",
            "pr.forBranch",
            "pr.threads",
        ]),
    );
    status(&workspace, &mut visual, 1, "feature/login", None, "abc1");
    assert!(proposal_reads(&effects(&mut commands)).is_empty());
    draft(&workspace, &mut visual, 2, login_draft());
    assert_eq!(offer(&workspace, &visual), None);
    assert!(!workspace.read_with(&visual, |this, _| this.pr_form_open()));
}

#[gpui::test]
fn the_default_branch_is_not_offered(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = review(cx, None);
    status(
        &workspace,
        &mut visual,
        1,
        "main",
        Some("origin/main"),
        "abc1",
    );
    assert_eq!(proposal_reads(&effects(&mut commands)), ["draft", "lookup"]);
    lookup(&workspace, &mut visual, 2, "main", serde_json::Value::Null);
    draft(
        &workspace,
        &mut visual,
        3,
        serde_json::json!({"branch": "main", "base": "main", "defaultBranch": "main",
            "remote": "origin", "ahead": 0, "generated": false,
            "problem": "main is the default branch: create a branch for the change first"}),
    );
    assert_eq!(offer(&workspace, &visual), None);
    assert!(!workspace.read_with(&visual, |this, _| this.pr_form_open()));
}

#[gpui::test]
fn a_branch_change_closes_the_form_and_ignores_the_old_draft(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = review(cx, None);
    status(&workspace, &mut visual, 1, "feature/login", None, "abc1");
    effects(&mut commands);
    lookup(
        &workspace,
        &mut visual,
        2,
        "feature/login",
        serde_json::Value::Null,
    );
    draft(&workspace, &mut visual, 3, login_draft());
    click(&mut visual, "review-create-pr");
    workspace.read_with(&visual, |this, _| assert!(this.pr_form_open()));
    // The agent checked out another branch.
    status(&workspace, &mut visual, 4, "feature/other", None, "def2");
    assert_eq!(proposal_reads(&effects(&mut commands)), ["draft", "lookup"]);
    workspace.read_with(&visual, |this, _| {
        assert!(this.review.pr.open.is_none());
        assert!(!this.pr_form_open());
    });
    // The old branch's draft (still in the slot, or answering late) is
    // not this branch's.
    draft(&workspace, &mut visual, 5, login_draft());
    assert_eq!(offer(&workspace, &visual), None);
    // Back on the first branch, the form starts again from its draft
    // rather than reopening.
    status(&workspace, &mut visual, 6, "feature/login", None, "abc1");
    effects(&mut commands);
    workspace.read_with(&visual, |this, _| assert!(!this.pr_form_open()));
}

#[gpui::test]
fn a_create_answered_after_a_branch_switch_attaches_to_its_own_branch(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = review(cx, None);
    status(&workspace, &mut visual, 1, "feature/login", None, "abc1");
    lookup(
        &workspace,
        &mut visual,
        2,
        "feature/login",
        serde_json::Value::Null,
    );
    draft(&workspace, &mut visual, 3, login_draft());
    click(&mut visual, "review-create-pr");
    effects(&mut commands);
    click(&mut visual, "review-pr-submit");
    let sent = match effects(&mut commands).as_slice() {
        [Command::Request(ContextRequest::Workspace(WorkspaceRequest::PrCreate(create)))] => {
            create.clone()
        }
        other => panic!("expected one create, got {} commands", other.len()),
    };
    assert_eq!(sent.branch, "feature/login");
    // The agent checks out another branch while the create runs.
    status(&workspace, &mut visual, 4, "feature/other", None, "def2");
    effects(&mut commands);
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Workspace(WorkspaceRequest::PrCreate(sent)),
        5,
        serde_json::json!({"created": true, "number": 12,
            "url": "https://github.com/o/r/pull/12", "state": "open",
            "pullRequest": pull_request(12, "open"), "published": true, "pushed": true}),
    );
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.extras.notice, "Opened pull request #12.")
    });
    // Not the checked-out branch's pull request...
    assert_eq!(offer(&workspace, &visual), None);
    // ...but the one it was opened from.
    status(&workspace, &mut visual, 6, "feature/login", None, "abc1");
    effects(&mut commands);
    assert!(matches!(offer(&workspace, &visual), Some(PrOffer::Open(link)) if link.number == 12));
}

#[gpui::test]
fn already_open_reports_commits_it_could_not_push(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = review(cx, None);
    status(&workspace, &mut visual, 1, "feature/login", None, "abc1");
    lookup(
        &workspace,
        &mut visual,
        2,
        "feature/login",
        serde_json::Value::Null,
    );
    draft(&workspace, &mut visual, 3, login_draft());
    click(&mut visual, "review-create-pr");
    effects(&mut commands);
    click(&mut visual, "review-pr-submit");
    let sent = match effects(&mut commands).as_slice() {
        [Command::Request(ContextRequest::Workspace(WorkspaceRequest::PrCreate(create)))] => {
            create.clone()
        }
        other => panic!("expected one create, got {} commands", other.len()),
    };
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Workspace(WorkspaceRequest::PrCreate(sent)),
        4,
        serde_json::json!({"created": false, "number": 7,
            "url": "https://github.com/o/r/pull/7", "state": "open",
            "pullRequest": pull_request(7, "open"), "published": false, "pushed": false,
            "pushError": "rejected (fetch first)"}),
    );
    workspace.read_with(&visual, |this, _| {
        assert_eq!(
            this.extras.notice,
            "Pull request #7 was already open for this branch. New commits were not pushed: rejected (fetch first)"
        )
    });
}

#[gpui::test]
fn the_lookup_is_asked_again_when_review_opens_or_focus_returns(cx: &mut TestAppContext) {
    use crate::ui::workspace::review::LOOKUP_EVERY;
    let (workspace, mut visual, mut commands, _updates) = review(cx, None);
    status(&workspace, &mut visual, 1, "feature/login", None, "abc1");
    assert_eq!(proposal_reads(&effects(&mut commands)), ["draft", "lookup"]);
    let reopen = |visual: &mut VisualTestContext| {
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.open_feature(Screen::Changes, window, cx)
            })
        });
        visual.run_until_parked();
    };
    // Throttled: the branch was just looked up.
    reopen(&mut visual);
    assert!(proposal_reads(&effects(&mut commands)).is_empty());
    visual
        .executor()
        .advance_clock(LOOKUP_EVERY + std::time::Duration::from_secs(1));
    reopen(&mut visual);
    assert_eq!(proposal_reads(&effects(&mut commands)), ["lookup"]);
    // Focus regained later: asked again, once.
    visual
        .executor()
        .advance_clock(LOOKUP_EVERY + std::time::Duration::from_secs(1));
    visual.deactivate_window();
    assert!(proposal_reads(&effects(&mut commands)).is_empty());
    visual.update(|window, _| window.activate_window());
    visual.run_until_parked();
    assert_eq!(proposal_reads(&effects(&mut commands)), ["lookup"]);
    visual.deactivate_window();
    visual.update(|window, _| window.activate_window());
    visual.run_until_parked();
    assert!(proposal_reads(&effects(&mut commands)).is_empty());
    // Not on Review: focus asks nothing.
    visual
        .executor()
        .advance_clock(LOOKUP_EVERY + std::time::Duration::from_secs(1));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.show_screen(Screen::Conversation, window, cx)
        })
    });
    visual.deactivate_window();
    visual.update(|window, _| window.activate_window());
    visual.run_until_parked();
    assert!(proposal_reads(&effects(&mut commands)).is_empty());
}

fn open_link(workspace: &Entity<Workspace>, visual: &mut VisualTestContext) {
    status(
        workspace,
        visual,
        1,
        "feature/login",
        Some("origin/feature/login"),
        "abc1",
    );
    draft(workspace, visual, 2, login_draft());
    lookup(
        workspace,
        visual,
        3,
        "feature/login",
        pull_request(7, "open"),
    );
    click(visual, "review-open-pr");
}

#[gpui::test]
fn the_branch_pull_request_opens_in_the_app(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = review(cx, None);
    open_link(&workspace, &mut visual);
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.screen, Screen::PullRequests);
        let item = this.reviews.selected.as_ref().expect("its page");
        assert_eq!(item.link.number, 7);
        assert_eq!(item.projects, [CWD]);
    });
    assert!(effects(&mut commands).iter().any(|c| matches!(c,
        Command::Request(ContextRequest::Workspace(WorkspaceRequest::PrDetails(pr)))
            if pr.url.ends_with("/pull/7"))));
    assert_eq!(cx.opened_url(), None);
}

#[gpui::test]
fn the_sessions_own_pull_request_opens_its_page(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = review(cx, None);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = (*this.view).clone();
            Arc::make_mut(&mut view.sessions.roster)[0].merge(
                &serde_json::json!({"compacting": false, "pullRequest": pull_request(7, "open")}),
            );
            this.update_view(Arc::new(view), window, cx);
        })
    });
    open_link(&workspace, &mut visual);
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.screen, Screen::PullRequest)
    });
}

#[gpui::test]
fn a_hub_that_cannot_read_pull_requests_opens_the_browser(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = review(
        cx,
        Some(vec![
            "git.status",
            "git.diff",
            "pr.draft",
            "pr.forBranch",
            "pr.create",
        ]),
    );
    open_link(&workspace, &mut visual);
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://github.com/o/r/pull/7")
    );
}

/// The form open on `feature/login`, filled from its draft.
fn form(
    cx: &mut TestAppContext,
) -> (
    Entity<Workspace>,
    VisualTestContext,
    tokio::sync::mpsc::Receiver<Command>,
    tokio::sync::watch::Sender<Arc<View>>,
) {
    let (workspace, mut visual, mut commands, updates) = review(cx, None);
    status(&workspace, &mut visual, 1, "feature/login", None, "abc1");
    lookup(
        &workspace,
        &mut visual,
        2,
        "feature/login",
        serde_json::Value::Null,
    );
    draft(&workspace, &mut visual, 3, login_draft());
    click(&mut visual, "review-create-pr");
    effects(&mut commands);
    (workspace, visual, commands, updates)
}

fn title(workspace: &Entity<Workspace>, visual: &VisualTestContext) -> String {
    workspace.read_with(visual, |this, cx| {
        this.extras.pr_title.read(cx).value().to_string()
    })
}

fn set_title(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, text: &str) {
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.extras
                .pr_title
                .update(cx, |i, cx| i.set_value(text.to_owned(), window, cx));
        })
    });
}

#[gpui::test]
fn what_was_written_survives_cancel(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = form(cx);
    // Untouched, the form starts from the newest draft.
    click(&mut visual, "review-pr-cancel");
    let mut newer = login_draft();
    newer["title"] = "Add login page and logout".into();
    draft(&workspace, &mut visual, 4, newer);
    click(&mut visual, "review-create-pr");
    assert_eq!(title(&workspace, &visual), "Add login page and logout");
    set_title(&workspace, &mut visual, "Mine");
    click(&mut visual, "review-pr-cancel");
    click(&mut visual, "review-create-pr");
    assert_eq!(title(&workspace, &visual), "Mine");
}

#[gpui::test]
fn the_model_writes_the_description_when_asked(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = form(cx);
    let written = |title: &str| {
        serde_json::json!({"branch": "feature/login", "base": "main", "ahead": 2,
            "title": title, "body": "Why and what.", "generated": true})
    };
    let mut ask = |visual: &mut VisualTestContext, number: u64, reply: serde_json::Value| {
        click(visual, "review-pr-write");
        match effects(&mut commands).as_slice() {
            [
                Command::Request(ContextRequest::Workspace(WorkspaceRequest::PrWrite {
                    cwd,
                    base: None,
                })),
            ] if cwd == CWD => {}
            other => panic!("expected one ask, got {} commands", other.len()),
        }
        if number == 6 {
            set_title(&workspace, visual, "Mine");
        }
        request_state(
            &workspace,
            visual,
            ContextRequest::Workspace(WorkspaceRequest::PrWrite {
                cwd: CWD.into(),
                base: None,
            }),
            number,
            reply,
        );
        visual.update(|window, _| window.refresh());
        visual.run_until_parked();
    };
    ask(&mut visual, 4, written("Let people log in"));
    assert_eq!(title(&workspace, &visual), "Let people log in");
    click(&mut visual, "review-pr-write-undo");
    assert_eq!(title(&workspace, &visual), "Add login page");
    // A model that is off or failed changes nothing and says why.
    ask(
        &mut visual,
        5,
        serde_json::json!({"branch": "feature/login", "title": "Add login page",
            "body": "", "generated": false, "modelError": "no model"}),
    );
    assert_eq!(title(&workspace, &visual), "Add login page");
    workspace.read_with(&visual, |this, _| {
        assert!(this.extras.notice.ends_with("no model"))
    });
    // Written over meanwhile: the user's words stay.
    ask(&mut visual, 6, written("Let people log in"));
    assert_eq!(title(&workspace, &visual), "Mine");
}

/// Only commits are proposed: the form says what stays behind, and goes to
/// it without losing what was written.
#[gpui::test]
fn uncommitted_files_are_said_to_be_left_out(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = form(cx);
    assert!(visual.debug_bounds("review-pr-uncommitted").is_none());
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Workspace(WorkspaceRequest::Changes { cwd: CWD.into() }),
        60,
        serde_json::json!({"branch": "feature/login", "ahead": 0, "behind": 0, "head": "abc1",
            "root": CWD, "files": [{"path": "a.rs", "staged": " ", "unstaged": "M"},
                {"path": "b.rs", "staged": "?", "unstaged": "?"}]}),
    );
    visual.update(|window, _| window.refresh());
    visual.run_until_parked();
    assert!(visual.debug_bounds("review-pr-uncommitted").is_some());
    set_title(&workspace, &mut visual, "My words");
    click(&mut visual, "review-pr-commit-first");
    effects(&mut commands);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            assert!(!this.pr_form_open());
            let message = this.extras.commit_message.read(cx).focus_handle(cx);
            assert!(message.is_focused(window));
        })
    });
    click(&mut visual, "review-create-pr");
    assert_eq!(title(&workspace, &visual), "My words");
}
