//! Worktrees after their work: a project's list on the Projects page, what
//! "Delete for good" says it leaves behind, the session whose folder is gone,
//! and what a merged pull request offers.
use super::*;
use serde_json::{Value, json};
use wks_native::requests::{LaunchRequest, SessionsRequest, WorkspaceRequest};

const URL: &str = "https://github.com/o/r/pull/12";

fn requests(commands: &mut tokio::sync::mpsc::Receiver<Command>) -> Vec<WorkspaceRequest> {
    effects(commands)
        .into_iter()
        .filter_map(|c| match c {
            Command::Request(ContextRequest::Workspace(request)) => Some(request),
            _ => None,
        })
        .collect()
}

/// Requests compare by what they say.
fn said(request: &WorkspaceRequest) -> String {
    format!("{request:?}")
}

fn asked(commands: &mut tokio::sync::mpsc::Receiver<Command>) -> Vec<String> {
    requests(commands).iter().map(said).collect()
}

fn answer(
    workspace: &Entity<Workspace>,
    visual: &mut VisualTestContext,
    request: WorkspaceRequest,
    number: u64,
    value: Value,
) {
    request_state(workspace, visual, request.into(), number, value);
    visual.update(|window, _| window.refresh());
    visual.run_until_parked();
}

/// Session "a" worked in the worktree /trees/shop/fix of /work/shop.
fn in_worktree(more: Value) -> View {
    let mut view = state("a");
    let session = &mut Arc::make_mut(&mut view.sessions.roster)[0];
    session.cwd = "/trees/shop/fix".into();
    session.project_cwd = "/work/shop".into();
    session.provider = "claude".into();
    session.merge(&more);
    view
}

fn show(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, view: View) {
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.demo = false;
            this.update_view(Arc::new(view), window, cx)
        })
    });
    visual.run_until_parked();
}

fn check(deleting: bool) -> WorkspaceRequest {
    WorkspaceRequest::WorktreeCheck {
        cwd: "/trees/shop/fix".into(),
        project: "/work/shop".into(),
        deleting,
    }
}

#[gpui::test]
fn a_project_lists_its_worktrees_and_what_only_they_hold(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    show(&workspace, &mut visual, in_worktree(json!({})));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.show_screen(Screen::Projects, window, cx);
            this.toggle_worktrees("/work/shop".into(), cx);
        })
    });
    visual.run_until_parked();
    let list = WorkspaceRequest::Worktrees {
        cwd: "/work/shop".into(),
    };
    assert!(asked(&mut commands).contains(&said(&list)));
    answer(
        &workspace,
        &mut visual,
        list.clone(),
        1,
        json!({"root": "/work/shop", "more": 0, "worktrees": [
            {"path": "/work/shop", "branch": "main", "main": true, "exists": true},
            {"path": "/trees/shop/fix", "branch": "wks/fix", "exists": true, "changes": 2,
             "ahead": 1, "unpushed": 1},
            {"path": "/trees/shop/gone", "branch": "wks/gone", "exists": false}],
            "branches": [{"branch": "wks/left", "ahead": 1, "unpushed": 1}]}),
    );
    bounds_of(&mut visual, "worktree-row-1");
    bounds_of(&mut visual, "worktree-branches");
    assert!(
        visual.debug_bounds("worktree-row-2").is_none(),
        "the project's own folder is not one of them"
    );
    assert!(
        visual.debug_bounds("worktree-open-1").is_none(),
        "nothing ran there"
    );
    assert!(visual.debug_bounds("worktree-new-1").is_none(), "no folder");
    click(&mut visual, "worktree-restore-1");
    assert_eq!(
        asked(&mut commands),
        [said(&WorkspaceRequest::WorktreeRestore {
            cwd: "/work/shop".into(),
            path: "/trees/shop/gone".into(),
            branch: "wks/gone".into(),
        })]
    );
    click(&mut visual, "worktree-new-0");
    workspace.read_with(&visual, |this, _| {
        assert!(this.new_session);
        assert_eq!(this.projects.cwd, "/trees/shop/fix");
    });
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.show_screen(Screen::Projects, window, cx);
        })
    });
    visual.run_until_parked();
    let _ = effects(&mut commands);
    click(&mut visual, "worktree-open-0");
    let sent = effects(&mut commands);
    assert!(
        sent.iter()
            .any(|c| matches!(c, Command::Select(id) if id == "a"))
    );
}

#[gpui::test]
fn deleting_a_session_names_the_work_its_worktree_still_holds(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    show(
        &workspace,
        &mut visual,
        in_worktree(json!({"mode": "stopped"})),
    );
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| this.open_feature(Screen::Recent, window, cx))
    });
    request_state(
        &workspace,
        &mut visual,
        ContextRequest::Sessions(SessionsRequest::Recent),
        1,
        json!({"history": true, "query": "", "cursor": null, "next": null, "sessions": [
            {"sessionId": "a", "name": "Fix", "cwd": "/trees/shop/fix",
             "projectCwd": "/work/shop", "provider": "claude", "mode": "stopped",
             "updatedAt": 900, "hidden": false}]}),
    );
    let _ = effects(&mut commands);
    click(&mut visual, "recent-delete-0");
    assert_eq!(asked(&mut commands), [said(&check(true))]);
    answer(
        &workspace,
        &mut visual,
        check(true),
        1,
        json!({"path": "/trees/shop/fix", "branch": "wks/fix", "exists": true,
               "changes": 2, "ahead": 1, "unpushed": 1}),
    );
    // The agent's own file is not this delete's to take.
    bounds_of(&mut visual, "recent-delete-keeps-0");
    bounds_of(&mut visual, "recent-delete-warning-0");
    workspace.read_with(&visual, |this, _| {
        let session = this.selected_session().unwrap();
        assert_eq!(
            this.delete_warning(session).as_deref(),
            Some("2 uncommitted files and 1 unpushed commit on wks/fix stay in /trees/shop/fix")
        );
    });
    // Nothing that is only there: nothing to say.
    answer(
        &workspace,
        &mut visual,
        check(true),
        2,
        json!({"path": "/trees/shop/fix", "branch": "wks/fix", "exists": true,
               "changes": 0, "ahead": 1, "unpushed": 0}),
    );
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.delete_warning(this.selected_session().unwrap()), None);
    });
}

#[gpui::test]
fn a_session_whose_worktree_is_gone_can_have_it_back_or_go_on_in_the_project(
    cx: &mut TestAppContext,
) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let view = in_worktree(json!({"mode": "stopped"}));
    show(&workspace, &mut visual, view.clone());
    assert!(asked(&mut commands).contains(&said(&check(false))));
    // Asked once, not with every view.
    let hint = workspace.read_with(&visual, |this, _| {
        this.stopped_hint(this.selected_session().unwrap())
    });
    assert_ne!(hint, "Ended · its folder is gone", "not known yet");
    let gone = json!({"path": "/trees/shop/fix", "exists": false, "project": true,
                      "branch": "wks/fix"});
    answer(&workspace, &mut visual, check(false), 1, gone);
    assert!(!asked(&mut commands).contains(&said(&check(false))));
    workspace.read_with(&visual, |this, _| {
        let session = this.selected_session().unwrap();
        assert_eq!(this.stopped_hint(session), "Ended · its folder is gone");
    });
    bounds_of(&mut visual, "lost-folder");
    click(&mut visual, "worktree-recreate");
    let restore = WorkspaceRequest::WorktreeRestore {
        cwd: "/work/shop".into(),
        path: "/trees/shop/fix".into(),
        branch: "wks/fix".into(),
    };
    assert!(asked(&mut commands).contains(&said(&restore)));
    // The other way: a fresh session in the project, briefed on this one.
    click(&mut visual, "worktree-use-project");
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.screen, Screen::Handoff);
        assert_eq!(this.projects.cwd, "/work/shop");
    });
    let sent = effects(&mut commands);
    assert!(sent.iter().any(|c| matches!(
        c,
        Command::Request(ContextRequest::Launch(LaunchRequest::Setup { .. }))
    )));
    click(&mut visual, "handoff-continue");
    let sent = effects(&mut commands);
    let handoff = sent.iter().find_map(|c| match c {
        Command::Handoff(request) => Some(request),
        _ => None,
    });
    assert_eq!(handoff.unwrap().successor.cwd, "/work/shop");
    // Made again: the folder is looked at once more, and is there.
    answer(&workspace, &mut visual, restore, 1, json!({"ok": true}));
    assert!(asked(&mut commands).contains(&said(&check(false))));
    answer(
        &workspace,
        &mut visual,
        check(false),
        2,
        json!({"path": "/trees/shop/fix", "exists": true, "branch": "wks/fix"}),
    );
    workspace.read_with(&visual, |this, _| {
        assert!(this.lost_folder(this.selected_session().unwrap()).is_none());
        assert_eq!(this.extras.notice, "The worktree of wks/fix is back.");
    });
}

#[gpui::test]
fn a_merged_pull_request_offers_what_is_left_to_do(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let link = |state: &str| {
        json!({"compacting": false,
            "references": [{"kind": "ticket", "key": "PROJ-7", "by": "user"}],
            "pullRequest": {"url": URL, "provider": "github", "repo": "o/r", "number": 12,
                "title": "Fix", "state": state, "sourceBranch": "wks/fix",
                "targetBranch": "main", "source": "agent"}})
    };
    show(&workspace, &mut visual, in_worktree(link("open")));
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.open_feature(Screen::PullRequest, window, cx)
        })
    });
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("merged-archive").is_none(),
        "not while it is open"
    );
    show(&workspace, &mut visual, in_worktree(link("merged")));
    assert!(visual.debug_bounds("merged-bring-back").is_none());
    // The hub moved it to Done.
    let mut moved = in_worktree(link("merged"));
    let done = json!({"version": 1, "done": {"a": {"at": 1, "by": "merge"}}});
    let done = wks_native::wire::dto::session_sets::triage_set(&done).unwrap();
    moved.sessions.set_triage(Some(done));
    show(&workspace, &mut visual, moved);
    assert!(asked(&mut commands).contains(&said(&WorkspaceRequest::TicketProviders)));
    answer(
        &workspace,
        &mut visual,
        WorkspaceRequest::TicketProviders,
        1,
        json!([{"id": "jira", "label": "Jira", "site": "https://acme.atlassian.net", "projects": ["PROJ"],
            "problems": [], "available": true, "signedIn": true, "canWrite": true}]),
    );
    bounds_of(&mut visual, "merged-archive");
    click(&mut visual, "merged-bring-back");
    assert!(effects(&mut commands).iter().any(|c| matches!(
        c,
        Command::Request(ContextRequest::Sessions(SessionsRequest::ChangeTriage {
            change: wks_native::sessions::requests::TriageChange::Restore { session }
        })) if session == "a"
    )));
    click(&mut visual, "merged-update-main");
    let update = WorkspaceRequest::UpdateDefault {
        cwd: "/work/shop".into(),
    };
    assert_eq!(
        asked(&mut commands),
        [said(&update.clone())],
        "the project's"
    );
    answer(
        &workspace,
        &mut visual,
        update,
        1,
        json!({"ok": true, "branch": "main", "remote": "origin", "commits": 1}),
    );
    workspace.read_with(&visual, |this, _| {
        assert_eq!(
            this.extras.notice,
            "main moved 1 commit forward, to origin/main."
        );
    });
    click(&mut visual, "merged-ticket-done");
    let moves = WorkspaceRequest::TicketMoves {
        key: "PROJ-7".into(),
    };
    assert_eq!(asked(&mut commands), [said(&moves.clone())]);
    answer(
        &workspace,
        &mut visual,
        moves,
        1,
        json!({"transitions": [
            {"id": "5", "name": "Drop", "status": "Won't do", "statusCategory": "done", "fields": []},
            {"id": "4", "name": "Finish", "status": "Done", "statusCategory": "done", "fields": []}]}),
    );
    let sent = requests(&mut commands);
    let [WorkspaceRequest::TicketWrite(write)] = sent.as_slice() else {
        panic!("one move, not {sent:?}");
    };
    assert_eq!(write.params()["transitionId"], "4", "{:?}", write.params());
}
