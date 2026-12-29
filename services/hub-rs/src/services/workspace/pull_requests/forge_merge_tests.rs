//! Merging, drafts and check logs on GitLab, Gitea and Azure DevOps, against
//! stand-ins. Gitea is tried for real in `live_tests.rs`.
use super::{
    Service,
    merge::{Merge, mark_ready, merge},
    model::*,
    review::tests::caller,
    tests::{Reply, Seen, fake},
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

const HEAD: &str = "1111111111111111111111111111111111111111";
const MOVED: &str = "2222222222222222222222222222222222222222";
const GITLAB: &str = "https://gitlab.com/team/app/-/merge_requests/3";
const GITEA: &str = "https://gitea.com/team/app/pulls/3";
const AZURE: &str = "https://dev.azure.com/org/proj/_git/app/pullrequest/9";

struct Desk {
    service: Arc<Service>,
    seen: Arc<Mutex<Vec<Seen>>>,
    url: &'static str,
}

/// A stand-in: `answer` gets a request's method, path (without what every one
/// has) and body, and how many writes came before it.
async fn desk(
    url: &'static str,
    answer: impl Fn(&str, &str, usize) -> (u16, Value) + Send + Sync + 'static,
) -> Desk {
    let writes = Mutex::new(0);
    let reply: Reply = Arc::new(move |seen| {
        let mut writes = writes.lock().unwrap();
        let before = *writes;
        *writes += usize::from(seen.method != "GET");
        let mut path = seen.path.as_str();
        for start in [
            "/gitlab/api/v4/projects/team%2Fapp",
            "/gitea/api/v1/repos/team/app",
            "/azure/org/proj/_apis",
            "/azure/org",
        ] {
            path = path.strip_prefix(start).unwrap_or(path);
        }
        answer(&seen.method, path, before)
    });
    let (service, seen) = fake(reply).await;
    Desk {
        service: Arc::new(service),
        seen,
        url,
    }
}

impl Desk {
    async fn options(&self) -> MergeOptions {
        let pr = self.service.parse(self.url, None).unwrap();
        self.service.merge_options(&pr).await.unwrap().unwrap()
    }

    async fn merge(&self, action: &str, method: &str) -> Value {
        self.try_merge(action, method).await.unwrap()
    }

    async fn try_merge(&self, action: &str, method: &str) -> anyhow::Result<Value> {
        let order: Merge = serde_json::from_value(json!({"url": self.url, "action": action,
            "commit": HEAD, "target": "main", "method": method, "overChecks": true,
            "requestId": "a"}))
        .unwrap();
        merge(self.service.clone(), caller(), order).await
    }

    async fn ready(&self) -> Value {
        let order = json!({"url": self.url, "commit": HEAD, "requestId": "a"});
        let order = serde_json::from_value(order).unwrap();
        mark_ready(self.service.clone(), caller(), order)
            .await
            .unwrap()
    }

    fn writes(&self) -> Vec<(String, String, Value)> {
        let seen = self.seen.lock().unwrap();
        seen.iter()
            .filter(|s| s.method != "GET")
            .map(|s| (s.method.clone(), s.path.clone(), s.body.clone()))
            .collect()
    }
}

fn with(mut node: Value, more: Value) -> Value {
    for (key, value) in more.as_object().unwrap() {
        node[key] = value.clone();
    }
    node
}

fn gitlab(more: Value) -> Value {
    let node = json!({"iid": 3, "title": "Fix", "state": "opened", "draft": false,
        "sha": HEAD, "target_branch": "main", "source_branch": "fix", "has_conflicts": false,
        "detailed_merge_status": "mergeable", "user": {"can_merge": true}, "squash": false,
        "author": {"username": "dj"}, "merge_when_pipeline_succeeds": false,
        "head_pipeline": {"status": "success"}});
    with(node, more)
}

fn gitlab_project(more: Value) -> Value {
    let project = json!({"merge_method": "merge", "squash_option": "default_off",
        "permissions": {"project_access": {"access_level": 30}, "group_access": null}});
    with(project, more)
}

#[tokio::test]
async fn gitlab_says_when_and_how_it_can_be_merged() {
    use MergeMethod::{Merge, Rebase, Squash};
    use MergeState::*;
    let running = json!({"status": "running"});
    let plain = json!({});
    for (node, project, state, methods, later) in [
        (json!({}), &plain, Ready, vec![Merge, Squash], false),
        (
            json!({"detailed_merge_status": "ci_still_running", "head_pipeline": running}),
            &plain,
            Blocked,
            vec![Merge, Squash],
            true,
        ),
        // The project does not ask for a pipeline that passed.
        (
            json!({"head_pipeline": running}),
            &plain,
            Checks,
            vec![Merge, Squash],
            true,
        ),
        (
            json!({"head_pipeline": {"status": "failed"}}),
            &plain,
            Checks,
            vec![Merge, Squash],
            false,
        ),
        (
            json!({"detailed_merge_status": "not_approved", "squash": true}),
            &plain,
            Blocked,
            vec![Squash],
            true,
        ),
        (
            json!({"detailed_merge_status": "need_rebase"}),
            &json!({"merge_method": "ff", "squash_option": "never"}),
            Behind,
            vec![Rebase],
            false,
        ),
        (
            json!({"has_conflicts": true}),
            &json!({"squash_option": "always"}),
            Conflicts,
            vec![Squash],
            false,
        ),
        (
            json!({"user": {"can_merge": false}}),
            &plain,
            Ready,
            vec![],
            false,
        ),
        (
            json!({"state": "merged"}),
            &plain,
            Ended,
            vec![Merge, Squash],
            false,
        ),
        // One of tomorrow's, and a server from before `detailed_…`.
        (
            json!({"detailed_merge_status": "new_rule"}),
            &plain,
            Blocked,
            vec![Merge, Squash],
            true,
        ),
        (
            json!({"detailed_merge_status": null, "merge_status": "can_be_merged"}),
            &plain,
            Ready,
            vec![Merge, Squash],
            false,
        ),
        // Without a pipeline running it would go past the train.
        (
            json!({"detailed_merge_status": "not_approved"}),
            &json!({"merge_trains_enabled": true}),
            Blocked,
            vec![Merge, Squash],
            false,
        ),
    ] {
        let said = format!("{node} {project}");
        let (node, project) = (gitlab(node), gitlab_project(project.clone()));
        let desk = desk(GITLAB, move |_, path, _| match path {
            "" => (200, project.clone()),
            _ => (200, node.clone()),
        })
        .await;
        let options = desk.options().await;
        assert_eq!(options.state, state, "{said}");
        assert_eq!(options.methods, methods, "{said}");
        assert_eq!(options.can_schedule, later, "{said}");
        assert!(options.push_cancels);
    }
}

#[tokio::test]
async fn gitlab_merges_the_commit_that_was_seen() {
    let running = json!({"detailed_merge_status": "ci_still_running",
        "head_pipeline": {"status": "running"}});
    let left = with(
        running.clone(),
        json!({"merge_when_pipeline_succeeds": true, "merge_user": {"username": "dj"}}),
    );
    let merged = json!({"state": "merged"});
    for (action, before, answer, status) in [
        ("now", json!({}), (200, gitlab(merged.clone())), "merged"),
        (
            "when-ready",
            running,
            (200, gitlab(left.clone())),
            "scheduled",
        ),
        (
            "cancel",
            left,
            (201, json!({"status": "success"})),
            "cancelled",
        ),
        ("now", json!({"sha": MOVED}), (500, Value::Null), "moved"),
        (
            "now",
            json!({"target_branch": "release"}),
            (500, Value::Null),
            "blocked",
        ),
        (
            "now",
            json!({"detailed_merge_status": "not_approved"}),
            (500, Value::Null),
            "blocked",
        ),
    ] {
        let desk = desk(GITLAB, move |method, path, _| match (method, path) {
            ("GET", "") => (200, gitlab_project(json!({}))),
            ("GET", _) => (200, gitlab(before.clone())),
            _ => answer.clone(),
        })
        .await;
        assert_eq!(desk.merge(action, "squash").await["status"], status);
        let writes = desk.writes();
        match status {
            "merged" => {
                assert!(writes[0].1.ends_with("/merge_requests/3/merge"));
                assert_eq!(writes[0].2, json!({"sha": HEAD, "squash": true}));
            }
            "scheduled" => assert_eq!(
                writes[0].2,
                json!({"sha": HEAD, "squash": true, "auto_merge": true,
                    "merge_when_pipeline_succeeds": true})
            ),
            "cancelled" => assert!(
                writes[0]
                    .1
                    .ends_with("/cancel_merge_when_pipeline_succeeds")
            ),
            _ => assert!(writes.is_empty(), "{status}: nothing is sent"),
        }
    }
}

#[tokio::test]
async fn a_lost_answer_is_looked_up_and_never_sent_again() {
    for (after, status) in [
        (json!({"state": "merged"}), "merged"),
        (json!({}), "uncertain"),
    ] {
        let desk = desk(GITLAB, move |method, path, writes| match (method, path) {
            ("GET", "") => (200, gitlab_project(json!({}))),
            ("GET", _) if writes > 0 => (200, gitlab(after.clone())),
            ("GET", _) => (200, gitlab(json!({}))),
            _ => (502, json!({"message": "bad gateway"})),
        })
        .await;
        assert_eq!(desk.merge("now", "merge").await["status"], status);
        assert_eq!(desk.writes().len(), 1);
    }
}

#[tokio::test]
async fn a_draft_by_its_title_ends_with_its_title() {
    let draft = json!({"title": "Draft: [draft] Fix: Draft: x", "draft": true,
        "detailed_merge_status": "draft_status"});
    let on_gitlab = desk(GITLAB, move |method, path, _| match (method, path) {
        ("GET", "") => (200, gitlab_project(json!({}))),
        ("GET", _) => (200, gitlab(draft.clone())),
        _ => (200, gitlab(json!({}))),
    })
    .await;
    assert_eq!(on_gitlab.ready().await["status"], "ready");
    assert_eq!(on_gitlab.writes()[0].2, json!({"title": "Fix: Draft: x"}));

    for (title, offered) in [
        ("wip: Fix", true),
        ("WIP: [wip]Fix", true),
        ("Entwurf: Fix", false),
    ] {
        let draft = json!({"title": title, "draft": true});
        let on_gitea = desk(GITEA, move |method, path, _| match method {
            "GET" => gitea(&draft, path),
            _ => (200, json!({"draft": false})),
        })
        .await;
        assert_eq!(on_gitea.options().await.can_mark_ready, offered, "{title}");
        if offered {
            assert_eq!(on_gitea.ready().await["status"], "ready");
            assert_eq!(on_gitea.writes()[0].2, json!({"title": "Fix"}));
        }
    }
}

/// What Gitea answers to a read of a pull request with `more` on it.
fn gitea(more: &Value, path: &str) -> (u16, Value) {
    let node = json!({"number": 3, "title": "Fix", "state": "open", "draft": false,
        "merged": false, "mergeable": true, "user": {"login": "dj"},
        "head": {"ref": "fix", "sha": HEAD}, "base": {"ref": "main"}});
    let statuses = json!([{"context": "ci / a", "status": more["ci"]}]);
    let reply = match path {
        "" => json!({"allow_merge_commits": true, "allow_squash_merge": true,
            "allow_rebase": false, "default_merge_style": "squash",
            "permissions": {"push": true}}),
        "/branches/main" => json!({"name": "main", "user_can_merge": true,
            "enable_status_check": more["required"].is_string(),
            "status_check_contexts": [more["required"]],
            "required_approvals": more["approvals"]}),
        "/pulls/3" => with(node, more.clone()),
        "/pulls/3/reviews" => json!([{"id": 1, "state": "APPROVED", "official": true,
            "user": {"login": "rev"}}]),
        path if path.ends_with("/status") && more["ci"].is_string() => {
            json!({"total_count": 1, "statuses": statuses})
        }
        path if path.ends_with("/status") => json!({"total_count": 0, "statuses": null}),
        path if path.ends_with("/statuses") && more["ci"].is_string() => statuses,
        path if path.ends_with("/timeline") => more["timeline"].clone(),
        path if path.ends_with("/dependencies") => json!([{"state": more["needs"]}]),
        _ => json!([]),
    };
    (200, reply)
}

#[tokio::test]
async fn gitea_says_when_it_can_be_merged_as_far_as_it_shows_its_rules() {
    use MergeState::*;
    for (more, state) in [
        (json!({}), Ready),
        (json!({"ci": "success", "required": "ci / *"}), Ready),
        (json!({"ci": "failure"}), Checks),
        (json!({"ci": "pending", "required": "ci / *"}), Blocked),
        (json!({"required": "ci / *"}), Blocked),
        (json!({"approvals": 1}), Ready),
        (json!({"approvals": 2}), Blocked),
        (json!({"mergeable": false}), Conflicts),
        (json!({"needs": "open"}), Blocked),
        (json!({"needs": "closed"}), Ready),
        (json!({"state": "closed"}), Ended),
    ] {
        let said = more.to_string();
        let desk = desk(GITEA, move |_, path, _| gitea(&more, path)).await;
        let options = desk.options().await;
        assert_eq!(options.state, state, "{said}");
        assert_eq!(options.methods, [MergeMethod::Squash, MergeMethod::Merge]);
        let later = state == Blocked && !said.contains("needs");
        assert_eq!(options.can_schedule, later, "{said}");
    }
}

/// Gitea and Azure DevOps leave a scheduled merge to whatever is pushed.
#[tokio::test]
async fn a_push_before_it_was_left_to_the_provider_takes_it_back() {
    for pushed in [false, true] {
        let head = if pushed { MOVED } else { HEAD };
        let blocked = json!({"ci": "pending", "required": "ci / *"});
        let after = with(
            blocked.clone(),
            json!({"head": {"ref": "fix", "sha": head}}),
        );
        let on_gitea = desk(GITEA, move |method, path, writes| match method {
            "GET" if writes == 0 => gitea(&blocked, path),
            "GET" => gitea(&after, path),
            _ => (201, Value::Null),
        })
        .await;
        let on_azure = desk(AZURE, move |method, path, writes| match method {
            "GET" if writes == 0 => azure(&json!({}), "queued", path),
            // Its last trial merge is still of the commit before.
            "GET" => match path {
                "/_apis/git/repositories/R/refs" => (
                    200,
                    json!({"value": [
                        {"name": "refs/heads/f2", "objectId": "3".repeat(40)},
                        {"name": "refs/heads/f", "objectId": head}]}),
                ),
                path => azure(&json!({}), "queued", path),
            },
            _ => (
                200,
                json!({"autoCompleteSetBy": {"id": "ME"}, "status": "active"}),
            ),
        })
        .await;
        let status = if pushed { "moved" } else { "scheduled" };
        for desk in [&on_gitea, &on_azure] {
            let done = desk.try_merge("when-ready", "squash").await;
            match done {
                Ok(done) => assert_eq!(done["status"], status, "{}", desk.url),
                // Azure DevOps does not name the new commit yet.
                Err(error) => {
                    assert!(pushed && desk.url == AZURE);
                    assert!(error.to_string().contains("pushed to meanwhile"), "{error}");
                }
            }
            assert_eq!(desk.writes().len(), 1 + usize::from(pushed));
        }
        let merge = &on_gitea.writes()[0].2;
        assert_eq!(merge["head_commit_id"], HEAD);
        assert_eq!(merge["force_merge"], false);
        assert_eq!(merge["merge_when_checks_succeed"], true);
        let auto = &on_azure.writes()[0].2;
        assert_eq!(auto["autoCompleteSetBy"]["id"], "ME");
        assert_eq!(auto["completionOptions"]["bypassPolicy"], false);
        if pushed {
            assert_eq!(on_gitea.writes()[1].0, "DELETE");
            let nobody = &on_azure.writes()[1].2["autoCompleteSetBy"]["id"];
            assert_eq!(nobody, "00000000-0000-0000-0000-000000000000");
        }
    }
}

/// What Azure DevOps answers to a read, with one required build that is
/// `build`.
fn azure(more: &Value, build: &str, path: &str) -> (u16, Value) {
    let node = json!({"pullRequestId": 9, "status": "active", "mergeStatus": "succeeded",
        "title": "T", "isDraft": false, "sourceRefName": "refs/heads/f",
        "targetRefName": "refs/heads/main", "createdBy": {"id": "a", "displayName": "Ann"},
        "repository": {"id": "R", "name": "app", "project": {"id": "P", "name": "proj"}},
        "completionOptions": {"mergeStrategy": "squash", "deleteSourceBranch": true},
        "lastMergeSourceCommit": {"commitId": HEAD}});
    let policy = |kind: &str, status: &str, settings: Value| {
        json!({"status": status, "context": {"buildId": 5, "lastMergeSourceCommitId": HEAD},
            "configuration": {"isEnabled": true, "isBlocking": true, "settings": settings,
                "type": {"id": kind}}})
    };
    let reply = match path {
        "/policy/evaluations" => json!({"value": [
            policy("0609b952-1397-4640-95ec-e00a01b2c241", build, json!({"displayName": "CI"})),
            policy("fa4e907d-c16b-4a4c-9dfa-4916e5d171ab", "approved",
                json!({"allowSquash": true, "allowNoFastForward": true, "allowRebase": false}))]}),
        "/connectionData" | "/_apis/connectionData" => json!({"authenticatedUser": {"id": "ME"}}),
        path if path.ends_with("/pullrequests/9") => with(node, more.clone()),
        _ => json!({"value": []}),
    };
    (200, reply)
}

#[tokio::test]
async fn azure_merges_what_its_policies_allow() {
    use MergeMethod::{Merge, Squash};
    use MergeState::*;
    for (more, build, state) in [
        (json!({}), "approved", Ready),
        (json!({}), "running", Blocked),
        (json!({"isDraft": true}), "approved", Draft),
        (json!({"mergeStatus": "conflicts"}), "approved", Conflicts),
        (json!({"mergeStatus": "queued"}), "approved", Unknown),
        (json!({"status": "abandoned"}), "approved", Ended),
    ] {
        let desk = desk(AZURE, move |_, path, _| azure(&more, build, path)).await;
        let options = desk.options().await;
        assert_eq!(options.state, state);
        assert_eq!(
            options.methods,
            [Squash, Merge],
            "the one chosen there first"
        );
        assert_eq!(options.can_mark_ready, state == Draft);
    }
    // It answers that it began, and is done some time later.
    let desk = desk(AZURE, |method, path, writes| match method {
        "GET" if writes == 0 => azure(&json!({}), "approved", path),
        "GET" => azure(&json!({"status": "completed"}), "approved", path),
        _ => (200, json!({"status": "active", "mergeStatus": "queued"})),
    })
    .await;
    assert_eq!(desk.merge("now", "merge").await["status"], "merged");
    assert_eq!(
        desk.writes()[0].2,
        json!({"status": "completed", "lastMergeSourceCommit": {"commitId": HEAD},
            "completionOptions": {"mergeStrategy": "noFastForward",
                "deleteSourceBranch": true, "bypassPolicy": false}})
    );
}

/// Every provider's log is read for a failed job of the commit only, and
/// only that is run again.
#[tokio::test]
async fn a_failed_check_is_read_and_run_again_where_it_ran() {
    for commit in [HEAD, MOVED] {
        let log = "2026-12-28T22:57:41.123456Z 00O+\u{1b}[0Ksection_start:17:step_script\r\u{1b}[0KDB_PASSWORD=hunter22\nboom\n";
        let on_gitlab = desk(GITLAB, move |_, path, _| match path {
            "" => (200, gitlab_project(json!({}))),
            "/jobs/8" => (
                200,
                json!({"id": 8, "status": "failed", "commit": {"id": commit}}),
            ),
            "/jobs/8/trace" => (200, json!({"raw": log})),
            "/jobs/8/retry" => (201, json!({"id": 9})),
            path if path.ends_with("/statuses") => (
                200,
                json!([{"id": 8, "name": "unit", "status": "failed",
                    "target_url": null},
                    {"id": 7, "name": "other", "status": "failed",
                    "target_url": "https://ci.example/7"}]),
            ),
            _ => (200, gitlab(json!({"head_pipeline": {"status": "failed"}}))),
        })
        .await;
        let page = "/team/app/actions/runs/4/jobs/0";
        let on_gitea = desk(GITEA, move |_, path, _| {
            let run = json!({"id": 40, "head_sha": commit, "status": "completed",
                "html_url": "https://gitea.com/team/app/actions/runs/4"});
            let job = json!({"id": 80, "head_sha": commit, "conclusion": "failure",
                "status": "completed", "html_url": format!("https://gitea.com{page}"),
                "steps": [{"name": "Unit", "conclusion": "failure"}]});
            match path {
                "/actions/runs" => (200, json!({"total_count": 1, "workflow_runs": [run]})),
                "/actions/runs/40/jobs" => (200, json!({"total_count": 1, "jobs": [job]})),
                "/actions/jobs/80/logs" => (200, json!({"raw": log})),
                "/actions/runs/40/jobs/80/rerun" => (201, json!({})),
                path if path.ends_with("/status") || path.ends_with("/statuses") => {
                    let list = json!([{"context": "ci / unit", "status": "failure",
                        "target_url": page}]);
                    match path.ends_with("/status") {
                        true => (200, json!({"total_count": 1, "statuses": list})),
                        false => (200, list),
                    }
                }
                path => gitea(&json!({}), path),
            }
        })
        .await;
        let on_azure = desk(AZURE, move |_, path, _| match path {
            "/build/builds/5" => (
                200,
                json!({"id": 5, "result": "failed", "sourceVersion": "3".repeat(40),
                    "triggerInfo": {}, "parameters": json!({
                        "system.pullRequest.sourceCommitId": commit}).to_string()}),
            ),
            "/build/builds/5/timeline" => (
                200,
                json!({"records": [
                    {"type": "Task", "name": "Late", "result": "failed",
                        "startTime": "2026-12-28T10:05:00Z", "log": {"id": 9}},
                    {"type": "Task", "name": "Unit", "result": "failed",
                        "startTime": "2026-12-28T10:01:00Z", "log": {"id": 7}}]}),
            ),
            "/build/builds/5/logs/7" => (200, json!({"raw": log})),
            path => azure(&json!({}), "rejected", path),
        })
        .await;
        for (desk, id) in [(on_gitlab, "8"), (on_gitea, "4-0"), (on_azure, "5")] {
            let pr = desk.service.parse(desk.url, None).unwrap();
            let read = desk.service.read_check_log(&pr, Some(id), None, None).await;
            let run = desk.service.rerun(&pr, Some(id)).await;
            if commit != HEAD {
                assert!(read.is_err() && run.is_err(), "{}", desk.url);
                assert!(desk.writes().is_empty());
                continue;
            }
            let read = read.unwrap();
            assert_eq!(read["text"], "DB_PASSWORD=[redacted]\nboom", "{}", desk.url);
            if id != "8" {
                assert_eq!(read["failedStep"], "Unit");
            }
            run.unwrap();
            let writes = desk.writes();
            assert_eq!(writes.len(), 1);
            let (method, path, _) = &writes[0];
            let expected = match id {
                "8" => ("POST", "/jobs/8/retry"),
                "5" => ("PATCH", "/build/builds/5"),
                _ => ("POST", "/actions/runs/40/jobs/80/rerun"),
            };
            assert_eq!(method, expected.0);
            assert!(path.ends_with(expected.1), "{path}");
        }
    }
}

/// Gitea and Azure DevOps run a check again under its old number.
#[test]
fn a_new_run_that_failed_too_is_news_though_its_number_stayed() {
    let failing = |run: &str| {
        let check = Check {
            name: "unit".into(),
            url: None,
            id: Some("5".into()),
            run: Some(run.into()),
        };
        Checks::new(HEAD.into(), [(check, Outcome::Failed)], false)
    };
    let known = super::links::ToldCi {
        failed: Some(HEAD.into()),
        broken: true,
        rerun: Some(failing("1").failing.iter().filter_map(Check::ran).collect()),
    };
    assert!(!known.news(&failing("1")));
    assert!(known.news(&failing("2")));
}

#[tokio::test]
async fn a_merge_left_with_an_unseen_push_is_not_called_scheduled() {
    let scheduled = json!([{"type": "pull_scheduled_merge", "user": {"login": "dj"}}]);
    let blocked = json!({"ci": "pending", "required": "ci / *"});
    let after = with(
        blocked.clone(),
        json!({"head": {"ref": "fix", "sha": MOVED}, "timeline": scheduled}),
    );
    let desk = desk(GITEA, move |method, path, writes| match method {
        "GET" if writes == 0 => gitea(&blocked, path),
        "GET" => gitea(&after, path),
        "DELETE" => (500, json!({"message": "no"})),
        _ => (201, Value::Null),
    })
    .await;
    assert!(desk.options().await.scheduled.is_none());
    let done = desk.merge("when-ready", "squash").await;
    assert_eq!(done["status"], "uncertain", "{done}");
    assert!(done["message"].as_str().unwrap().contains("pushed to"));
    assert!(desk.options().await.scheduled.is_some());
}

#[tokio::test]
async fn gitea_counts_only_the_statuses_of_a_page() {
    let (service, _) = fake(Arc::new(|request| {
        if !request.path.ends_with("/status") {
            let path = request.path.strip_prefix("/gitea/api/v1/repos/team/app");
            return gitea(&json!({}), path.unwrap_or(&request.path));
        }
        let page = request
            .query
            .split('&')
            .find_map(|q| q.strip_prefix("page="));
        let (count, last) = match page {
            Some("1") => (50, "success"),
            Some("2") => (10, "failure"),
            _ => (0, "success"),
        };
        let statuses: Vec<_> = (0..count)
            .map(|n| {
                let status = if n + 1 == count { last } else { "success" };
                json!({"id": n, "context": format!("{last} {n}"), "status": status})
            })
            .collect();
        (200, json!({"total_count": count, "statuses": statuses}))
    }))
    .await;
    let pr = service.parse(GITEA, None).unwrap();
    let options = service.merge_options(&pr).await.unwrap().unwrap();
    assert_eq!(options.state, MergeState::Checks);
    let checks = service.pull_request(&pr).await.unwrap().checks.unwrap();
    assert_eq!((checks.total, checks.failed), (60, 1));
}
