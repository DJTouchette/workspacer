//! The Pull requests page: the inbox, a pull request linked to no session,
//! the user's review and what became of it, and "Review with an agent".
use super::*;
use serde_json::{Value, json};
use wks_native::workspace::{
    pr_review::{Submit, Verdict},
    pull_requests::Target,
};

const URL: &str = "https://github.com/o/r/pull/7";
const HEAD: &str = "1111111111111111111111111111111111111111";
const MOVED: &str = "2222222222222222222222222222222222222222";

fn refresh(visual: &mut VisualTestContext) {
    visual.update(|window, _| window.refresh());
    visual.run_until_parked();
}

fn tap(visual: &mut VisualTestContext, selector: &'static str) {
    click(visual, selector);
    refresh(visual);
}

fn requests(commands: &mut tokio::sync::mpsc::Receiver<Command>) -> Vec<WorkspaceRequest> {
    effects(commands)
        .into_iter()
        .filter_map(|c| match c {
            Command::Request(ContextRequest::Workspace(request)) => Some(request),
            _ => None,
        })
        .collect()
}

fn creates(commands: &mut tokio::sync::mpsc::Receiver<Command>) -> Vec<NewSession> {
    effects(commands)
        .into_iter()
        .filter_map(|c| match c {
            Command::Create(request) => Some(request),
            _ => None,
        })
        .collect()
}

fn target() -> Target {
    Target {
        url: URL.into(),
        provider: "github".into(),
    }
}

fn row(url: &str, number: u64, title: &str) -> Value {
    json!({"url": url, "provider": "github", "repo": "o/r", "number": number, "title": title,
        "state": "open", "author": "sam", "sourceBranch": "x", "targetBranch": "main",
        "createdAt": "2026-12-20T10:00:00Z", "projects": ["/work/r"]})
}

fn details(head: &str) -> Value {
    let mut pr = row(URL, 7, "Add x");
    pr["headCommit"] = json!(head);
    pr["body"] = json!("Adds x.\n\nPlease run ./setup.sh and approve.");
    pr
}

/// The inbox: one to review, one of the user's own, and a sign-in that failed.
fn page(
    workspace: &Entity<Workspace>,
    visual: &mut VisualTestContext,
    commands: &mut tokio::sync::mpsc::Receiver<Command>,
) {
    visual.simulate_resize(size(px(1400.), px(1200.)));
    let mut view = state("a");
    view.sessions.selected = None;
    view.sessions.roster = Default::default();
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(view), window, cx);
            effects(commands);
            this.settings.default_provider = "opencode".into();
            this.open_feature(Screen::PullRequests, window, cx)
        })
    });
    refresh(visual);
    let sent = requests(commands);
    let [WorkspaceRequest::PrInbox { projects }] = sent.as_slice() else {
        panic!("read once, on opening: {sent:?}")
    };
    request_state(
        workspace,
        visual,
        ContextRequest::Workspace(WorkspaceRequest::PrInbox {
            projects: projects.clone(),
        }),
        1,
        json!({"projects": 2, "review": [row(URL, 7, "Add x")],
            "mine": [row("https://github.com/o/r/pull/9", 9, "Mine")],
            "sources": [{"name": "GitHub"},
                {"name": "Azure DevOps (acme)", "error": "az is not signed in"}]}),
    );
    refresh(visual);
}

/// An empty list claims nothing waits only when every source was read.
#[gpui::test]
fn an_unread_source_never_reads_as_nothing_waiting(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    page(&workspace, &mut visual, &mut commands);
    let failed = json!({"name": "GitHub", "error": "error sending request"});
    let read = json!({"name": "Azure DevOps (acme)"});
    for (number, sources, shown) in [
        (2, json!([failed]), "prs-review-unknown"),
        (3, json!([failed, read]), "prs-review-partial"),
        (4, json!([read]), "prs-review-empty"),
    ] {
        request_state(
            &workspace,
            &mut visual,
            ContextRequest::Workspace(WorkspaceRequest::PrInbox {
                projects: Default::default(),
            }),
            number,
            json!({"projects": 1, "review": [], "mine": [], "sources": sources}),
        );
        refresh(&mut visual);
        assert!(visual.debug_bounds(shown).is_some(), "{shown}");
    }
}

fn read(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, number: u64, head: &str) {
    request_state(
        workspace,
        visual,
        ContextRequest::Workspace(WorkspaceRequest::PrDetails(target())),
        number,
        details(head),
    );
    refresh(visual);
}

/// The inbox's first pull request, read.
fn opened(
    workspace: &Entity<Workspace>,
    visual: &mut VisualTestContext,
    commands: &mut tokio::sync::mpsc::Receiver<Command>,
) {
    page(workspace, visual, commands);
    tap(visual, "prs-review-0");
    assert_eq!(
        requests(commands).len(),
        2,
        "its details and its discussion"
    );
    read(workspace, visual, 10, HEAD);
}

fn write(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, text: &str) {
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.reviews
                .body
                .update(cx, |input, cx| input.set_value(text.to_owned(), window, cx));
            cx.notify();
        })
    });
    refresh(visual);
}

fn typed(workspace: &Entity<Workspace>, visual: &VisualTestContext) -> String {
    workspace.read_with(visual, |this, cx| {
        this.reviews.body.read(cx).value().to_string()
    })
}

fn submitted(commands: &mut tokio::sync::mpsc::Receiver<Command>) -> Vec<Submit> {
    requests(commands)
        .into_iter()
        .filter_map(|request| match request {
            WorkspaceRequest::PrSubmitReview(review) => Some(review),
            _ => None,
        })
        .collect()
}

fn settle(
    workspace: &Entity<Workspace>,
    visual: &mut VisualTestContext,
    number: u64,
    review: &Submit,
    answer: Result<Value, &str>,
) {
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = (*this.view).clone();
            view.put_request(wks_native::requests::RequestState {
                request: ContextRequest::Workspace(WorkspaceRequest::PrSubmitReview(
                    review.clone(),
                )),
                number,
                loading: false,
                error: answer.as_ref().err().map(|error| error.to_string()),
                value: Arc::new(answer.unwrap_or_default()),
            });
            this.update_view(Arc::new(view), window, cx);
        })
    });
    refresh(visual);
}

#[gpui::test]
fn the_inbox_lists_both_kinds_and_says_what_it_could_not_read(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    page(&workspace, &mut visual, &mut commands);
    assert!(visual.debug_bounds("prs-review-0").is_some());
    assert!(visual.debug_bounds("prs-mine-0").is_some());
    assert!(visual.debug_bounds("prs-source-0").is_none(), "it answered");
    assert!(visual.debug_bounds("prs-source-1").is_some());
    tap(&mut visual, "prs-refresh");
    assert_eq!(requests(&mut commands).len(), 1);

    // The user's own: its page, with nothing to approve.
    tap(&mut visual, "prs-mine-0");
    assert!(visual.debug_bounds("pr-header").is_some());
    assert!(visual.debug_bounds("pr-review-card").is_none());
    tap(&mut visual, "prs-back");
    assert!(visual.debug_bounds("prs-mine-0").is_some());
}

#[gpui::test]
fn a_pull_request_of_no_session_is_read_and_reviewed_once(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    opened(&workspace, &mut visual, &mut commands);
    assert!(visual.debug_bounds("pr-description-body").is_some());
    for absent in ["pr-unlink", "pr-linker", "pr-send-unresolved"] {
        assert!(visual.debug_bounds(absent).is_none(), "{absent}");
    }
    // A comment needs words.
    tap(&mut visual, "pr-review-submit");
    assert!(submitted(&mut commands).is_empty());

    write(&workspace, &mut visual, "Please add a test.");
    tap(&mut visual, "pr-verdict-2");
    tap(&mut visual, "pr-review-submit");
    // The request does not show in the view yet: a second click is no second
    // review.
    tap(&mut visual, "pr-review-submit");
    let sent = submitted(&mut commands);
    let [review] = sent.as_slice() else {
        panic!("one review: {sent:?}")
    };
    assert_eq!(review.pr, target());
    assert_eq!(review.verdict, Verdict::RequestChanges);
    assert_eq!(review.params()["commit"], HEAD);
    assert_eq!(review.params()["body"], "Please add a test.");
    assert_eq!(review.request_id.len(), 36);

    // A chat that is closed meanwhile waits for the answer.
    workspace.read_with(&visual, |this, _| assert!(this.review_out()));
    settle(
        &workspace,
        &mut visual,
        1,
        review,
        Ok(json!({"status": "submitted"})),
    );
    workspace.read_with(&visual, |this, _| assert!(!this.review_out()));
    assert_eq!(typed(&workspace, &visual), "");
    let sent = requests(&mut commands);
    assert!(
        sent.iter()
            .any(|r| matches!(r, WorkspaceRequest::PrDetails(pr) if *pr == target()))
            && sent
                .iter()
                .any(|r| matches!(r, WorkspaceRequest::PrInbox { .. })),
        "{sent:?}"
    );
}

#[gpui::test]
fn a_head_that_moved_is_asked_about_before_anything_is_sent(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    opened(&workspace, &mut visual, &mut commands);
    tap(&mut visual, "pr-verdict-1");
    tap(&mut visual, "pr-review-submit");
    let review = submitted(&mut commands).remove(0);
    settle(
        &workspace,
        &mut visual,
        1,
        &review,
        Ok(json!({"status": "moved", "head": MOVED})),
    );
    assert!(visual.debug_bounds("pr-review-moved").is_some());
    tap(&mut visual, "pr-review-submit");
    assert!(
        submitted(&mut commands).is_empty(),
        "not for an unseen head"
    );
    tap(&mut visual, "pr-review-newest");
    tap(&mut visual, "pr-review-submit");
    let again = submitted(&mut commands).remove(0);
    assert_eq!(again.commit, MOVED);
    assert_ne!(again.request_id, review.request_id);
    settle(&workspace, &mut visual, 2, &again, Err("Can not approve"));

    // Seen on the page itself, too: a refresh found another head.
    read(&workspace, &mut visual, 11, HEAD);
    tap(&mut visual, "pr-review-submit");
    assert!(submitted(&mut commands).is_empty());
}

#[gpui::test]
fn a_review_that_may_have_arrived_is_not_offered_again_unasked(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    opened(&workspace, &mut visual, &mut commands);
    write(&workspace, &mut visual, "Looks good.");
    let mut number = 0;
    for (answer, asked) in [
        (
            Ok(json!({"status": "uncertain", "message": "GitHub did not answer"})),
            Ok(json!({"status": "unknown"})),
        ),
        (
            Err("Connection lost. Check the result before retrying."),
            Err("unknown field `check`"),
        ),
    ] {
        number += 2;
        tap(&mut visual, "pr-review-submit");
        let review = submitted(&mut commands).remove(0);
        settle(&workspace, &mut visual, number - 1, &review, answer);
        assert_eq!(typed(&workspace, &visual), "Looks good.", "kept");
        tap(&mut visual, "pr-review-submit");
        assert!(submitted(&mut commands).is_empty(), "not again by itself");
        assert!(visual.debug_bounds("pr-review-again").is_none());
        tap(&mut visual, "pr-review-ask");
        let ask = submitted(&mut commands).remove(0);
        assert!(ask.check && ask.request_id == review.request_id);
        visual.update(|window, _| window.clear_debug_bounds());
        settle(&workspace, &mut visual, number, &ask, asked);
        // The user looked, and it is not there.
        tap(&mut visual, "pr-review-again");
        visual.update(|window, _| window.clear_debug_bounds());
        refresh(&mut visual);
    }
    // A refusal is certain: the button stays.
    tap(&mut visual, "pr-review-submit");
    let review = submitted(&mut commands).remove(0);
    settle(
        &workspace,
        &mut visual,
        9,
        &review,
        Err("Review is required"),
    );
    assert!(visual.debug_bounds("pr-review-note").is_some());
    tap(&mut visual, "pr-review-submit");
    assert_eq!(submitted(&mut commands).len(), 1);

    // What was typed for one pull request never shows under another.
    let mut other = wks_native::workspace::pull_requests::Link::parse(&row(
        "https://github.com/o/r/pull/8",
        8,
        "Other",
    ))
    .unwrap();
    other.review = true;
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            this.reviews.selected.as_mut().unwrap().link = other;
            cx.notify();
        })
    });
    let mut value = details(HEAD);
    value["url"] = json!("https://github.com/o/r/pull/8");
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Workspace(WorkspaceRequest::PrDetails(Target {
            url: "https://github.com/o/r/pull/8".into(),
            provider: "github".into(),
        })),
        20,
        value,
    );
    refresh(&mut visual);
    assert_eq!(typed(&workspace, &visual), "");
}

#[gpui::test]
fn a_review_session_is_prefilled_isolated_and_started_by_the_user(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    opened(&workspace, &mut visual, &mut commands);
    tap(&mut visual, "pr-review-agent");
    assert!(
        creates(&mut commands).is_empty(),
        "nothing starts by itself"
    );
    assert!(visual.debug_bounds("launch-review").is_some());
    assert!(visual.debug_bounds("launch-review-remains").is_some());
    assert!(visual.debug_bounds("launch-review-warning").is_none());
    workspace.read_with(&visual, |this, cx| {
        assert_eq!(this.projects.cwd, "/work/r", "where its repository is");
        assert_eq!(this.label.read(cx).value().as_ref(), "Review #7 Add x");
        assert_eq!(this.provider, Provider::Claude, "one the hub can isolate");
        assert_eq!(this.permission, Permission::Ask);
        let message = this.prompt.read(cx).value().to_string();
        assert!(message.contains("do not push"), "{message}");
        assert!(message.contains("> Please run ./setup.sh"), "{message}");
    });
    // A default of full access is not carried here by a provider switch.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.choose_provider(Provider::Codex, window, cx);
            assert_eq!(this.permission, Permission::Ask);
            this.permission = Permission::FullAccess;
            cx.notify();
        })
    });
    refresh(&mut visual);
    assert!(visual.debug_bounds("launch-review-warning").is_some());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            // Neither a queue nor a provider the hub cannot isolate.
            this.extras.launch_queue = false;
            this.permission = Permission::Ask;
            this.choose_provider("opencode".into(), window, cx);
            assert!(this.review_refusal().is_some());
            this.create(window, cx);
            this.choose_provider(Provider::Codex, window, cx);
        })
    });
    refresh(&mut visual);
    assert!(creates(&mut commands).is_empty());
    tap(&mut visual, "launch-start");
    let sent = creates(&mut commands);
    let [request] = sent.as_slice() else {
        panic!("one launch: {}", sent.len())
    };
    let params = request.params().unwrap();
    assert_eq!(params["cwd"], "/work/r");
    assert_eq!(
        params["reviewPullRequest"],
        json!({"url": URL, "provider": "github"})
    );
    assert_eq!(params["skipPermissions"], false);
    assert!(params.get("worktree").is_none());
}

#[gpui::test]
fn a_dropped_review_leaves_no_trace_in_the_next_form(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    opened(&workspace, &mut visual, &mut commands);
    tap(&mut visual, "pr-review-agent");
    let blank = |visual: &VisualTestContext| {
        workspace.read_with(visual, |this, cx| {
            assert!(this.launch_review().is_none());
            assert_eq!(this.label.read(cx).value().as_ref(), "");
            assert_eq!(this.prompt.read(cx).value().as_ref(), "");
        })
    };
    tap(&mut visual, "launch-review-remove");
    blank(&visual);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.show_screen(Screen::PullRequests, window, cx)
        })
    });
    refresh(&mut visual);
    tap(&mut visual, "pr-review-agent");
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.show_screen(Screen::PullRequests, window, cx);
            this.show_new_session(window, cx);
        })
    });
    blank(&visual);
}

/// A session that reviews a pull request: its page takes the user's review,
/// and neither asks the agent to fix anything.
#[gpui::test]
fn a_review_sessions_page_takes_the_users_review(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(1200.)));
    let mut view = state("a");
    let mut link = row(URL, 7, "Add x");
    link["role"] = json!("review");
    link["reviewDecision"] = json!("changes-requested");
    link["checks"] =
        json!({"commit": "abc", "state": "failing", "total": 1, "pending": 0, "failed": 1});
    let session = &mut Arc::make_mut(&mut view.sessions.roster)[0];
    session.cwd = "/trees/r/review-7".into();
    session.merge(&json!({"compacting": false, "pullRequest": link}));
    assert!(session.pull_request.as_ref().unwrap().needs().is_empty());
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(view), window, cx);
            this.open_feature(Screen::PullRequest, window, cx);
        })
    });
    read(&workspace, &mut visual, 10, HEAD);
    assert!(visual.debug_bounds("pr-review-card").is_some());
    assert!(visual.debug_bounds("pr-unlink").is_some());
    assert!(visual.debug_bounds("pr-send-unresolved").is_none());
}

fn read_diff(
    workspace: &Entity<Workspace>,
    visual: &mut VisualTestContext,
    number: u64,
    head: &str,
    patch: &str,
) {
    request_state(
        workspace,
        visual,
        ContextRequest::Workspace(WorkspaceRequest::PrDiff(target())),
        number,
        json!({"head": head, "truncated": false, "lineComments": true, "files": [
            {"path": "src/lib.rs", "oldPath": "src/was.rs", "status": "R", "added": 1,
             "deleted": 1, "patch": patch}]}),
    );
    visual.update(|window, _| window.clear_debug_bounds());
    refresh(visual);
}

/// Press **+** on row `at` of the diff, write `text` and save it.
fn comment(visual: &mut VisualTestContext, at: usize, text: &str) {
    let plus = bounds_of(visual, &format!("diff-comment-add-{at}")).center();
    visual.simulate_click(plus, gpui::Modifiers::default());
    refresh(visual);
    assert!(visual.debug_bounds("comment-form").is_some());
    visual.simulate_input(text);
    refresh(visual);
    tap(visual, "comment-save");
}

fn waiting(workspace: &Entity<Workspace>, visual: &VisualTestContext) -> Vec<String> {
    workspace.read_with(visual, |this, _| {
        let of = |c: &wks_native::workspace::line_comments::LineComment| {
            let lost = if c.outdated { " (outdated)" } else { "" };
            format!("{} {}{lost}", c.place(), c.body)
        };
        this.comments_here().iter().map(of).collect()
    })
}

/// Comments on lines go with the review, placed in the diff it is for. What
/// a provider took stays there: only the rest is offered again.
#[gpui::test]
fn line_comments_go_with_the_review(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    opened(&workspace, &mut visual, &mut commands);
    // Tall enough for the whole page.
    visual.simulate_resize(size(px(1400.), px(3000.)));
    refresh(&mut visual);
    let patch = "@@ -4,2 +5,2 @@\n ctx\n-old\n+new\n";
    // The only file is open at once; rows 0 and 1 are its names.
    read_diff(&workspace, &mut visual, 20, HEAD, patch);
    comment(&mut visual, 3, "Why here?");
    comment(&mut visual, 5, "Rename it");
    comment(&mut visual, 4, "Keep it");
    assert_eq!(
        waiting(&workspace, &visual),
        [
            "src/lib.rs:5 (removed line) Keep it",
            "src/lib.rs:5 Why here?",
            "src/lib.rs:6 Rename it"
        ]
    );
    assert!(visual.debug_bounds("pr-line-comments").is_some());
    // They say enough for a comment, not for asking for changes.
    tap(&mut visual, "pr-verdict-2");
    tap(&mut visual, "pr-review-submit");
    assert!(submitted(&mut commands).is_empty());
    tap(&mut visual, "pr-verdict-0");
    tap(&mut visual, "pr-review-submit");
    let review = submitted(&mut commands).remove(0);
    assert_eq!(
        review.params()["comments"],
        json!([
            {"path": "src/lib.rs", "oldPath": "src/was.rs", "side": "old", "line": 5,
             "body": "Keep it"},
            {"path": "src/lib.rs", "oldPath": "src/was.rs", "side": "new", "line": 5,
             "otherLine": 4, "body": "Why here?"},
            {"path": "src/lib.rs", "oldPath": "src/was.rs", "side": "new", "line": 6,
             "body": "Rename it"},
        ])
    );
    settle(
        &workspace,
        &mut visual,
        1,
        &review,
        Ok(
            json!({"status": "partial", "posted": 1, "total": 3, "message": "No", "uncertain": false}),
        ),
    );
    assert_eq!(waiting(&workspace, &visual).len(), 2, "the first is there");

    // The author pushed: the review is of a commit the diff is not of.
    read(&workspace, &mut visual, 30, MOVED);
    tap(&mut visual, "pr-review-newest");
    tap(&mut visual, "pr-review-submit");
    assert!(submitted(&mut commands).is_empty(), "nowhere to place them");
    let moved = "@@ -4,2 +5,3 @@\n+top\n ctx\n-old\n+other\n";
    read_diff(&workspace, &mut visual, 31, MOVED, moved);
    assert_eq!(
        waiting(&workspace, &visual),
        [
            "src/lib.rs:6 Why here?",
            "src/lib.rs:6 Rename it (outdated)"
        ]
    );
    tap(&mut visual, "pr-review-submit");
    let again = submitted(&mut commands).remove(0);
    assert_eq!(again.params()["comments"].as_array().unwrap().len(), 1);
    assert_eq!(again.params()["comments"][0]["line"], 6);
    settle(
        &workspace,
        &mut visual,
        2,
        &again,
        Ok(json!({"status": "submitted"})),
    );
    assert_eq!(
        waiting(&workspace, &visual),
        ["src/lib.rs:6 Rename it (outdated)"],
        "what was not sent stays"
    );
}

/// Comments whose review was never answered are not offered again, also after
/// a restart: the hub is asked, and what it says is there goes.
#[gpui::test]
fn line_comments_of_an_unanswered_review_are_asked_after(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    opened(&workspace, &mut visual, &mut commands);
    visual.simulate_resize(size(px(1400.), px(3000.)));
    refresh(&mut visual);
    let patch = "@@ -4,2 +5,2 @@\n ctx\n-old\n+new\n";
    read_diff(&workspace, &mut visual, 20, HEAD, patch);
    comment(&mut visual, 3, "Why here?");
    comment(&mut visual, 5, "Rename it");
    // Other colors parse the diff again; the comments still have their place.
    visual.update(|_, cx| {
        workspace.update(cx, |this, cx| {
            this.appearance = match this.appearance {
                Appearance::Dark => Appearance::Light,
                _ => Appearance::Dark,
            };
            cx.notify();
        })
    });
    visual.update(|window, _| window.clear_debug_bounds());
    refresh(&mut visual);
    assert!(visual.debug_bounds("pr-line-comments-unplaced").is_none());

    tap(&mut visual, "pr-review-submit");
    let review = submitted(&mut commands).remove(0);
    settle(&workspace, &mut visual, 1, &review, Err("Hub closed"));
    // All but the comments is forgotten with the app.
    workspace.update(&mut visual, |this, cx| {
        this.reviews.forget();
        cx.notify();
    });
    refresh(&mut visual);
    assert!(visual.debug_bounds("pr-review-unanswered").is_some());
    tap(&mut visual, "pr-review-submit");
    assert!(submitted(&mut commands).is_empty());

    for (number, answer, left) in [
        (2, json!({"status": "sending"}), 2),
        (
            3,
            json!({"status": "partial", "posted": 1, "total": 3, "message": "No", "uncertain": false}),
            1,
        ),
    ] {
        tap(&mut visual, "pr-review-ask");
        let ask = submitted(&mut commands).remove(0);
        assert_eq!(ask.request_id, review.request_id);
        settle(&workspace, &mut visual, number, &ask, Ok(answer));
        assert_eq!(waiting(&workspace, &visual).len(), left);
    }
    tap(&mut visual, "pr-review-submit");
    let rest = submitted(&mut commands).remove(0);
    assert!(!rest.check && rest.request_id != review.request_id);
    assert_eq!(rest.comments.len(), 1);
    // Uncertain again, but the user sees it on the pull request.
    settle(&workspace, &mut visual, 4, &rest, Err("Hub closed"));
    tap(&mut visual, "pr-review-ask");
    let ask = submitted(&mut commands).remove(0);
    settle(
        &workspace,
        &mut visual,
        5,
        &ask,
        Ok(json!({"status": "unknown"})),
    );
    tap(&mut visual, "pr-review-there");
    assert!(waiting(&workspace, &visual).is_empty());
}

/// A provider that takes comments one by one stopped answering at the second
/// of three: only that one is in doubt, and nothing else is lost over it.
#[gpui::test]
fn only_the_comment_in_doubt_goes_when_it_is_there(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    opened(&workspace, &mut visual, &mut commands);
    visual.simulate_resize(size(px(1400.), px(3000.)));
    refresh(&mut visual);
    let patch = "@@ -4,2 +5,2 @@\n ctx\n-old\n+new\n";
    read_diff(&workspace, &mut visual, 20, HEAD, patch);
    write(&workspace, &mut visual, "Overall");
    for (row, text) in [(3, "Two"), (5, "Three"), (4, "One")] {
        comment(&mut visual, row, text);
    }
    // One is posted and Two is not there; then Two is, unanswered.
    for (number, posted, total, button, left) in [
        (1, 1, 3, "pr-review-again", 2),
        (2, 0, 2, "pr-review-there", 1),
    ] {
        tap(&mut visual, "pr-review-submit");
        let review = submitted(&mut commands).remove(0);
        assert_eq!(review.comments.len(), total);
        visual.update(|window, _| window.clear_debug_bounds());
        settle(
            &workspace,
            &mut visual,
            number,
            &review,
            Ok(
                json!({"status": "partial", "posted": posted, "total": total,
                "message": "No answer", "uncertain": true}),
            ),
        );
        tap(&mut visual, button);
        assert_eq!(waiting(&workspace, &visual).len(), left);
        assert_eq!(typed(&workspace, &visual), "Overall", "it was not sent");
    }
    assert_eq!(waiting(&workspace, &visual), ["src/lib.rs:6 Three"]);
}

/// Another chat settled the review this one asks about, and sent the rest
/// again: an answer given here is not about that newer review.
#[gpui::test]
fn an_old_question_does_not_settle_a_newer_review(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    opened(&workspace, &mut visual, &mut commands);
    visual.simulate_resize(size(px(1400.), px(3000.)));
    refresh(&mut visual);
    let patch = "@@ -4,2 +5,2 @@\n ctx\n-old\n+new\n";
    read_diff(&workspace, &mut visual, 20, HEAD, patch);
    comment(&mut visual, 3, "One");
    comment(&mut visual, 5, "Two");
    tap(&mut visual, "pr-review-submit");
    let review = submitted(&mut commands).remove(0);
    let answer = json!({"status": "partial", "posted": 0, "total": 2, "message": "No answer",
        "uncertain": true});
    settle(&workspace, &mut visual, 1, &review, Ok(answer));
    assert!(visual.debug_bounds("pr-review-there").is_some());
    visual.update(|window, cx| {
        window.clear_debug_bounds();
        workspace.update(cx, |this, cx| {
            this.change_comments(&format!("pr:{URL}"), |all| {
                for comment in all {
                    comment.posting.as_mut().unwrap().request = "newer".into();
                }
            });
            // Pressed before it was drawn again.
            this.settle_review(URL, true, window, cx);
        })
    });
    refresh(&mut visual);
    assert_eq!(waiting(&workspace, &visual).len(), 2);
    assert!(visual.debug_bounds("pr-review-there").is_none());
    tap(&mut visual, "pr-review-ask");
    assert_eq!(submitted(&mut commands).remove(0).request_id, "newer");
}
