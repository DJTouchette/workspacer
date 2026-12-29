//! The merge card: a merge takes two presses and is sent once for the commit
//! on screen; leaving it to the provider, taking that back, and drafts.
use super::*;
use serde_json::{Value, json};
use wks_native::workspace::{
    pr_merge::{Action, Method, Order},
    pull_requests::Target,
};

const URL: &str = "https://github.com/o/r/pull/12";
const HEAD: &str = "1111111111111111111111111111111111111111";
const MOVED: &str = "2222222222222222222222222222222222222222";

type Commands = tokio::sync::mpsc::Receiver<Command>;

fn target() -> Target {
    Target {
        url: URL.into(),
        provider: "github".into(),
    }
}

fn refresh(visual: &mut VisualTestContext) {
    visual.update(|window, _| {
        window.clear_debug_bounds();
        window.refresh();
    });
    visual.run_until_parked();
}

fn tap(visual: &mut VisualTestContext, selector: &'static str) {
    click(visual, selector);
    refresh(visual);
}

fn orders(commands: &mut Commands) -> Vec<Order> {
    effects(commands)
        .into_iter()
        .filter_map(|c| match c {
            Command::Request(ContextRequest::Workspace(WorkspaceRequest::PrMerge(order))) => {
                Some(order)
            }
            _ => None,
        })
        .collect()
}

fn row() -> Value {
    json!({"url": URL, "provider": "github", "repo": "o/r", "number": 12, "title": "Add x",
        "state": "open", "sourceBranch": "x", "targetBranch": "main", "source": "agent"})
}

/// Reads the pull request with `merge` on it.
fn read(
    workspace: &Entity<Workspace>,
    visual: &mut VisualTestContext,
    number: u64,
    head: &str,
    merge: Value,
) {
    let mut details = row();
    details["headCommit"] = json!(head);
    details["merge"] = merge;
    if details["merge"].is_object() && details["merge"]["target"].is_null() {
        details["merge"]["target"] = json!("main");
    }
    request_state(
        workspace,
        visual,
        ContextRequest::Workspace(WorkspaceRequest::PrDetails(target())),
        number,
        details,
    );
    refresh(visual);
}

fn settle(
    workspace: &Entity<Workspace>,
    visual: &mut VisualTestContext,
    number: u64,
    order: &Order,
    answer: Result<Value, &str>,
) {
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = (*this.view).clone();
            view.put_request(wks_native::requests::RequestState {
                request: ContextRequest::Workspace(WorkspaceRequest::PrMerge(order.clone())),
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

/// The Pull request page of a session linked to one that `merge` describes.
fn opened(
    workspace: &Entity<Workspace>,
    visual: &mut VisualTestContext,
    commands: &mut Commands,
    merge: Value,
) {
    visual.simulate_resize(size(px(1400.), px(1000.)));
    let mut view = state("a");
    let session = &mut Arc::make_mut(&mut view.sessions.roster)[0];
    session.cwd = "/repo".into();
    session.merge(&json!({"compacting": false, "pullRequest": row()}));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(view), window, cx);
            this.open_feature(Screen::PullRequest, window, cx)
        })
    });
    visual.run_until_parked();
    read(workspace, visual, 10, HEAD, merge);
    effects(commands);
}

fn ready() -> Value {
    json!({"state": "ready", "methods": ["merge", "squash"], "canSchedule": false})
}

#[gpui::test]
fn a_merge_is_confirmed_and_sent_once(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    opened(&workspace, &mut visual, &mut commands, ready());
    tap(&mut visual, "pr-merge-method-1");
    tap(&mut visual, "pr-merge-now");
    assert!(orders(&mut commands).is_empty(), "asked first");
    tap(&mut visual, "pr-merge-back");
    assert!(visual.debug_bounds("pr-merge-question").is_none());
    tap(&mut visual, "pr-merge-now");
    tap(&mut visual, "pr-merge-confirm");
    // The first request does not show in the view yet.
    tap(&mut visual, "pr-merge-now");
    let sent = orders(&mut commands);
    let [order] = sent.as_slice() else {
        panic!("one merge: {sent:?}")
    };
    assert_eq!((&order.pr, order.commit.as_str()), (&target(), HEAD));
    assert_eq!(
        order.action,
        Action::Merge {
            method: Method::Squash,
            over_checks: false
        }
    );
    settle(
        &workspace,
        &mut visual,
        1,
        order,
        Ok(json!({"status": "merged"})),
    );
    assert!(visual.debug_bounds("pr-merge-note").is_some());
    let after = effects(&mut commands);
    assert!(after.iter().any(|c| matches!(c,
        Command::Request(ContextRequest::Workspace(WorkspaceRequest::PrDetails(pr))) if *pr == target())));
    // Not offered again from what was read before it.
    tap(&mut visual, "pr-merge-now");
    assert!(visual.debug_bounds("pr-merge-question").is_none());
}

#[gpui::test]
fn a_question_about_another_commit_is_asked_anew(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    opened(&workspace, &mut visual, &mut commands, ready());
    tap(&mut visual, "pr-merge-now");
    read(&workspace, &mut visual, 11, MOVED, ready());
    assert!(visual.debug_bounds("pr-merge-question").is_none());
    tap(&mut visual, "pr-merge-now");
    tap(&mut visual, "pr-merge-confirm");
    let order = orders(&mut commands).remove(0);
    assert_eq!(order.commit, MOVED);
    settle(
        &workspace,
        &mut visual,
        1,
        &order,
        Ok(json!({"status": "moved", "head": HEAD})),
    );
    // Only once the new head was read.
    tap(&mut visual, "pr-merge-now");
    assert!(visual.debug_bounds("pr-merge-question").is_none());
    read(&workspace, &mut visual, 12, HEAD, ready());
    tap(&mut visual, "pr-merge-now");
    assert!(visual.debug_bounds("pr-merge-question").is_some());
}

#[gpui::test]
fn a_question_goes_when_it_is_no_longer_the_one_to_ask(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    opened(&workspace, &mut visual, &mut commands, ready());
    let changed = |key: &str, value: Value| {
        let mut merge = ready();
        merge[key] = value;
        merge
    };
    for (number, merge) in (11u64..).step_by(2).zip([
        changed("target", json!("release")),
        changed("state", json!("checks")),
        changed("state", json!("blocked")),
        changed("scheduled", json!({"method": "squash", "by": "sam"})),
        changed("methods", json!(["squash"])),
    ]) {
        if visual.debug_bounds("pr-merge-question").is_none() {
            tap(&mut visual, "pr-merge-now");
        }
        assert!(visual.debug_bounds("pr-merge-question").is_some());
        read(&workspace, &mut visual, number, HEAD, merge.clone());
        assert!(
            visual.debug_bounds("pr-merge-question").is_none(),
            "{merge}"
        );
        read(&workspace, &mut visual, number + 1, HEAD, ready());
    }
}

#[gpui::test]
fn a_note_goes_with_the_next_look(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let blocked = json!({"state": "blocked", "methods": ["squash"], "canSchedule": true});
    opened(&workspace, &mut visual, &mut commands, blocked.clone());
    tap(&mut visual, "pr-merge-later");
    let order = orders(&mut commands).remove(0);
    assert_eq!(order.target, "main");
    let answer = Ok(json!({"status": "scheduled"}));
    settle(&workspace, &mut visual, 1, &order, answer);
    // Every request of the app takes a number, so there are gaps.
    read(&workspace, &mut visual, 13, HEAD, blocked.clone());
    assert!(visual.debug_bounds("pr-merge-note").is_some());
    // Somebody took it back on GitHub.
    read(&workspace, &mut visual, 20, HEAD, blocked);
    assert!(visual.debug_bounds("pr-merge-note").is_none());
}

#[gpui::test]
fn an_uncertain_merge_is_not_offered_until_looked_at(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let checks = json!({"state": "checks", "methods": ["squash"], "canSchedule": false,
        "scheduleProblem": "None is required."});
    opened(&workspace, &mut visual, &mut commands, checks.clone());
    for (number, answer) in [
        (
            1,
            Ok(json!({"status": "uncertain", "message": "no answer"})),
        ),
        (2, Err("Connection lost. Check the result before retrying.")),
    ] {
        tap(&mut visual, "pr-merge-now");
        tap(&mut visual, "pr-merge-confirm");
        let order = orders(&mut commands).remove(0);
        assert_eq!(
            order.action,
            Action::Merge {
                method: Method::Squash,
                over_checks: true
            },
            "it said that checks failed"
        );
        settle(&workspace, &mut visual, number, &order, answer);
        read(
            &workspace,
            &mut visual,
            20 + number * 2,
            HEAD,
            checks.clone(),
        );
        tap(&mut visual, "pr-merge-now");
        assert!(visual.debug_bounds("pr-merge-question").is_none());
        tap(&mut visual, "pr-merge-look");
        read(
            &workspace,
            &mut visual,
            21 + number * 2,
            HEAD,
            checks.clone(),
        );
    }
}

#[gpui::test]
fn what_github_does_by_itself_is_set_and_taken_back(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let blocked = json!({"state": "blocked", "methods": ["squash"], "canSchedule": true});
    opened(&workspace, &mut visual, &mut commands, blocked);
    assert!(
        visual.debug_bounds("pr-merge-now").is_none(),
        "not past the rules"
    );
    tap(&mut visual, "pr-merge-later");
    let order = orders(&mut commands).remove(0);
    assert_eq!(order.action, Action::WhenReady(Method::Squash));
    settle(
        &workspace,
        &mut visual,
        1,
        &order,
        Ok(json!({"status": "scheduled"})),
    );
    let set = json!({"state": "blocked", "methods": ["squash"],
        "scheduled": {"method": "squash", "by": "dj"}});
    read(&workspace, &mut visual, 11, HEAD, set);
    assert!(visual.debug_bounds("pr-merge-scheduled").is_some());
    assert!(visual.debug_bounds("pr-merge-later").is_none());
    tap(&mut visual, "pr-merge-cancel");
    assert_eq!(orders(&mut commands).remove(0).action, Action::Cancel);
}

#[gpui::test]
fn a_draft_is_made_ready_and_nothing_is_offered_without_access(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let draft = json!({"state": "draft", "methods": ["squash"], "canMarkReady": true});
    opened(&workspace, &mut visual, &mut commands, draft);
    assert!(visual.debug_bounds("pr-merge-now").is_none());
    tap(&mut visual, "pr-ready");
    assert_eq!(orders(&mut commands).remove(0).action, Action::MarkReady);
    for merge in [
        Value::Null,
        json!({"state": "ready", "methods": [], "canSchedule": false}),
    ] {
        read(&workspace, &mut visual, 11, HEAD, merge);
        assert!(visual.debug_bounds("pr-merge-card").is_none());
    }
}
