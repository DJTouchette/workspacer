//! Both providers against a local stand-in for their APIs, and detection
//! against a real repository.
use super::{
    ProjectGit, Service,
    links::Links,
    model::{CheckState, Decision, Mergeable, State},
    project_git,
    remote::Kind,
};
use crate::services::{platform::paths, shell::config::Config};
use axum::response::IntoResponse;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use workspacer_kernel::ProjectPath;

#[derive(Clone, Debug)]
pub(crate) struct Seen {
    pub(crate) method: String,
    pub(crate) path: String,
    pub(crate) query: String,
    pub(crate) auth: String,
    pub(crate) body: Value,
}

pub(crate) type Reply = Arc<dyn Fn(&Seen) -> (u16, Value) + Send + Sync>;

/// A server that records every request and answers with `reply`.
pub(crate) async fn fake(reply: Reply) -> (Service, Arc<Mutex<Vec<Seen>>>) {
    let seen = Arc::new(Mutex::new(Vec::<Seen>::new()));
    let log = seen.clone();
    let app = axum::Router::new().fallback(move |request: axum::extract::Request| {
        let (log, reply) = (log.clone(), reply.clone());
        async move {
            let (parts, body) = request.into_parts();
            let bytes = axum::body::to_bytes(body, 1 << 20).await.unwrap();
            let request = Seen {
                method: parts.method.to_string(),
                path: parts.uri.path().to_owned(),
                query: parts.uri.query().unwrap_or_default().to_owned(),
                auth: parts
                    .headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or_default()
                    .to_owned(),
                body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
            };
            let (status, value) = reply(&request);
            log.lock().unwrap().push(request);
            let status = axum::http::StatusCode::from_u16(status).unwrap();
            // `{"raw": text}` is answered as that text, as a log is.
            match value["raw"].as_str() {
                Some(text) => (status, text.to_owned()).into_response(),
                None => (status, axum::Json(value)).into_response(),
            }
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (Service::for_tests(&base, Arc::new(Links::memory())), seen)
}

pub(crate) fn query_text(seen: &Seen) -> &str {
    seen.body["query"].as_str().unwrap_or_default()
}

#[tokio::test]
async fn github_threads_map_review_threads_and_the_conversation() {
    let (service, seen) = fake(Arc::new(|_| {
        (200, json!({"data": {"repository": {"pullRequest": {
            "reviewThreads": {"pageInfo": {"hasPreviousPage": false}, "nodes": [
                {"id": "T1", "isResolved": false, "isOutdated": true, "path": "src/lib.rs",
                 "line": null, "originalLine": 12,
                 "comments": {"nodes": [{"id": "C1", "author": {"login": "rev"},
                    "body": "Rename this", "createdAt": "2026-10-16T10:00:00Z", "url": "https://x/c1"}]}},
                {"id": "T2", "isResolved": true, "isOutdated": false, "path": "README.md", "line": 3,
                 "comments": {"nodes": [{"id": "C2", "author": null, "body": "ok"}]}}
            ]},
            "comments": {"pageInfo": {"hasPreviousPage": true}, "nodes": [
                {"id": "IC1", "author": {"login": "lead"}, "body": "Looks close"}
            ]}
        }}}}))
    }))
    .await;
    let pr = service
        .parse("https://github.com/o/r/pull/9", None)
        .unwrap();
    let threads = service.threads(&pr).await.unwrap();
    assert!(threads.truncated, "the conversation had older comments");
    assert_eq!(threads.unresolved(), 1);
    let ids: Vec<_> = threads.threads.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ids, ["conversation", "T1", "T2"]);
    let t1 = &threads.threads[1];
    assert_eq!(
        (t1.path.as_deref(), t1.line, t1.outdated, t1.resolved),
        (Some("src/lib.rs"), Some(12), true, false)
    );
    assert_eq!(threads.threads[2].comments[0].author, "ghost");
    assert!(!threads.threads[0].resolvable);
    let seen = seen.lock().unwrap();
    assert_eq!(seen[0].path, "/github/graphql");
    assert_eq!(seen[0].auth, "Bearer gh-token");
    assert_eq!(
        seen[0].body["variables"],
        json!({"owner":"o","name":"r","number":9})
    );
}

#[tokio::test]
async fn github_pull_request_states_and_branch_lookup() {
    let (service, seen) = fake(Arc::new(|request| {
        let node = json!({"id": "PR_1", "number": 4, "title": "Add PR links",
            "url": "https://github.com/o/r/pull/4", "state": "OPEN", "isDraft": true,
            "headRefName": "feature/pr", "baseRefName": "main", "author": {"login": "dj"}, "isCrossRepository": false});
        if query_text(request).contains("pullRequests(") {
            (
                200,
                json!({"data": {"repository": {"pullRequests": {"nodes": [node]}}}}),
            )
        } else {
            (200, json!({"data": {"repository": {"pullRequest": node}}}))
        }
    }))
    .await;
    let pr = service
        .parse("https://github.com/o/r/pull/4", None)
        .unwrap();
    let details = service.pull_request(&pr).await.unwrap();
    assert_eq!(details.state, State::Draft);
    assert_eq!(
        (
            details.source_branch.as_str(),
            details.target_branch.as_str()
        ),
        ("feature/pr", "main")
    );
    let found = with_provider!(service, Kind::Github, |p| {
        super::GitProvider::for_branch(p, &pr.repo, "feature/pr").await
    })
    .unwrap()
    .unwrap();
    assert_eq!(found.number, 4);
    let seen = seen.lock().unwrap();
    assert_eq!(seen[1].body["variables"]["branch"], "feature/pr");
}

#[tokio::test]
async fn github_conversation_replies_become_top_level_comments() {
    let (service, seen) = fake(Arc::new(|request| {
        if query_text(request).contains("addComment") {
            (
                200,
                json!({"data": {"addComment": {"commentEdge": {"node":
                {"id": "IC9", "author": {"login": "dj"}, "body": "Done"}}}}}),
            )
        } else {
            (
                200,
                json!({"data": {"repository": {"pullRequest": {"id": "PR_NODE"}}}}),
            )
        }
    }))
    .await;
    let pr = service
        .parse("https://github.com/o/r/pull/2", None)
        .unwrap();
    let comment = service.reply(&pr, "conversation", "Done").await.unwrap();
    assert_eq!(comment.id, "IC9");
    {
        let seen = seen.lock().unwrap();
        assert_eq!(
            seen[1].body["variables"],
            json!({"subject":"PR_NODE","body":"Done"})
        );
    }
    let refused = service.set_resolved(&pr, "conversation", true).await;
    assert!(
        refused
            .unwrap_err()
            .to_string()
            .contains("cannot be resolved")
    );
}

#[tokio::test]
async fn github_errors_surface_the_graphql_message() {
    let (service, _) = fake(Arc::new(|_| {
        (
            200,
            json!({"errors": [{"message": "Could not resolve to a Repository"}]}),
        )
    }))
    .await;
    let pr = service
        .parse("https://github.com/o/missing/pull/1", None)
        .unwrap();
    let error = service.pull_request(&pr).await.unwrap_err().to_string();
    assert!(
        error.contains("Could not resolve to a Repository"),
        "{error}"
    );
}

fn details_node() -> Value {
    json!({"id": "PR", "number": 9, "title": "T", "url": "https://github.com/o/r/pull/9",
        "state": "OPEN", "headRefName": "f", "baseRefName": "main", "author": {"login": "dj"},
        "body": "Why", "reviewDecision": null, "mergeable": "CONFLICTING",
        "reviews": {"pageInfo": {"hasPreviousPage": true}, "nodes": [
            {"id": "R1", "state": "CHANGES_REQUESTED", "body": "Split it", "author": {"login": "rev"}},
            {"id": "R2", "state": "PENDING", "body": "unsent", "author": {"login": "dj"}}]},
        "reviewThreads": {"nodes": []}, "comments": {"nodes": []},
        "commits": {"nodes": [{"commit": {"oid": "abc", "statusCheckRollup": {"contexts": {"nodes": [
            {"__typename": "StatusContext", "context": "ci/legacy", "state": "SUCCESS"}]}}}}]}})
}

fn run(workflow: &str, event: &str, name: &str, started: u32, conclusion: &str) -> Value {
    json!({"__typename": "CheckRun", "name": name, "status": "COMPLETED", "conclusion": conclusion,
        "startedAt": format!("2026-12-0{started}T00:00:00Z"),
        "checkSuite": {"workflowRun": {"event": event, "workflow": {"name": workflow}}}})
}

#[tokio::test]
async fn github_details_come_with_the_threads_in_one_request() {
    let (service, seen) = fake(Arc::new(|_| {
        (
            200,
            json!({"data": {"repository": {"pullRequest": details_node()}}}),
        )
    }))
    .await;
    let pr = service
        .parse("https://github.com/o/r/pull/9", None)
        .unwrap();
    let details = service.read(&pr).await.unwrap().details.unwrap();
    assert_eq!(seen.lock().unwrap().len(), 1);
    assert_eq!(details.body.as_deref(), Some("Why"));
    assert_eq!(details.mergeable, Some(Mergeable::Conflicts));
    assert_eq!(details.review_decision, Some(Decision::ChangesRequested));
    let reviews = details.reviews.as_ref().unwrap();
    assert_eq!((reviews.len(), reviews[0].body.as_str()), (1, "Split it"));
    assert!(details.reviews_truncated);
    let checks = details.checks.as_ref().unwrap();
    assert_eq!(
        (checks.state, checks.commit.as_str()),
        (CheckState::Passing, "abc")
    );
    let brief = details.brief();
    assert!(brief.body.is_none() && brief.reviews.is_none() && brief.checks.is_some());
}

#[tokio::test]
async fn github_checks_are_read_to_the_last_page_and_only_their_latest_run_counts() {
    let (service, seen) = fake(Arc::new(|request| {
        let mut node = details_node();
        let contexts = &mut node["commits"]["nodes"][0]["commit"]["statusCheckRollup"]["contexts"];
        *contexts = if request.body["variables"]["after"] == "c1" {
            json!({"nodes": [run("CI", "push", "build", 2, "SUCCESS"),
                run("CI", "pull_request", "build", 1, "FAILURE"),
                run("CI", "push", "lint", 1, "SKIPPED")]})
        } else {
            json!({"pageInfo": {"hasNextPage": true, "endCursor": "c1"},
                "nodes": [run("CI", "push", "build", 1, "TIMED_OUT")]})
        };
        (200, json!({"data": {"repository": {"pullRequest": node}}}))
    }))
    .await;
    let pr = service
        .parse("https://github.com/o/r/pull/9", None)
        .unwrap();
    let checks = service.pull_request(&pr).await.unwrap().checks.unwrap();
    assert_eq!(seen.lock().unwrap().len(), 2);
    assert_eq!((checks.total, checks.failed), (3, 1), "{checks:?}");
    assert_eq!(checks.failing[0].name, "CI / build");
    assert!(!checks.truncated);
}

/// A token that may not read checks, and a server that does not know a
/// field, each cost only that part.
#[tokio::test]
async fn github_parts_that_cannot_be_read_are_left_out() {
    let (service, _) = fake(Arc::new(|_| {
        let mut node = details_node();
        node["commits"]["nodes"][0]["commit"]["statusCheckRollup"] = Value::Null;
        (200, json!({"data": {"repository": {"pullRequest": node}}, "errors": [
            {"type": "FORBIDDEN", "message": "Resource not accessible by personal access token",
             "path": ["repository", "pullRequest", "commits", "nodes", 0, "commit", "statusCheckRollup"]}]}))
    }))
    .await;
    let pr = service
        .parse("https://github.com/o/r/pull/9", None)
        .unwrap();
    let details = service.read(&pr).await.unwrap().details.unwrap();
    assert!(details.checks.is_none(), "unknown is not 'no checks'");
    assert_eq!(details.reviews.unwrap().len(), 1);

    let (service, seen) = fake(Arc::new(|request| {
        if query_text(request).contains("reviewDecision") {
            return (
                200,
                json!({"errors": [
                {"message": "Field 'reviewDecision' doesn't exist on type 'PullRequest'",
                 "path": ["query", "repository", "pullRequest", "reviewDecision"]}]}),
            );
        }
        let mut node = details_node();
        for part in ["body", "reviewDecision", "mergeable", "reviews", "commits"] {
            node.as_object_mut().unwrap().remove(part);
        }
        (200, json!({"data": {"repository": {"pullRequest": node}}}))
    }))
    .await;
    let details = service.read(&pr).await.unwrap().details.unwrap();
    assert_eq!((details.title.as_str(), details.number), ("T", 9));
    assert!(details.checks.is_none() && details.reviews.is_none() && details.body.is_none());
    assert_eq!(seen.lock().unwrap().len(), 2);

    let (service, seen) = fake(Arc::new(|_| {
        (200, json!({"data": {"repository": {"pullRequest": null}}, "errors": [
            {"type": "NOT_FOUND", "message": "Could not resolve", "path": ["repository", "pullRequest"]}]}))
    }))
    .await;
    assert!(service.read(&pr).await.is_err());
    assert_eq!(
        seen.lock().unwrap().len(),
        1,
        "asking less would not find it"
    );
}

const ADO_PR: &str = "https://dev.azure.com/contoso/Fabrikam%20Fiber/_git/web/pullrequest/31";

#[tokio::test]
async fn azure_threads_skip_system_noise_and_read_status() {
    let (service, seen) = fake(Arc::new(|_| {
        (200, json!({"value": [
            {"id": 1, "status": "active", "threadContext": {"filePath": "/src/app.ts",
                "rightFileStart": {"line": 40}},
             "comments": [{"id": 1, "author": {"displayName": "Rev"}, "content": "Null check?",
                "commentType": "text", "publishedDate": "2026-10-16T09:00:00Z"}]},
            {"id": 2, "status": "fixed", "comments": [
                {"id": 1, "author": {"displayName": "Lead"}, "content": "Ship it", "commentType": "text"}]},
            {"id": 3, "comments": [{"id": 1, "content": "Rev voted 10", "commentType": "system"}]},
            {"id": 4, "isDeleted": true, "status": "active", "comments": [
                {"id": 1, "content": "gone", "commentType": "text"}]}
        ]}))
    }))
    .await;
    let pr = service.parse(ADO_PR, None).unwrap();
    let threads = service.threads(&pr).await.unwrap();
    let ids: Vec<_> = threads.threads.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ids, ["1", "2"]);
    assert_eq!(threads.threads[0].path.as_deref(), Some("src/app.ts"));
    assert_eq!(threads.threads[0].line, Some(40));
    assert!(threads.threads[1].resolved);
    assert_eq!(threads.unresolved(), 1);
    let seen = seen.lock().unwrap();
    assert_eq!(
        seen[0].path,
        "/azure/contoso/Fabrikam%20Fiber/_apis/git/repositories/web/pullrequests/31/threads"
    );
    assert_eq!(seen[0].query, "api-version=7.1");
    assert_eq!(seen[0].auth, "Basic ado-token");
}

#[tokio::test]
async fn azure_details_read_votes_policies_and_commit_statuses() {
    let reply = |forbidden: bool| -> Reply {
        Arc::new(move |request: &Seen| {
            if request.path.ends_with("/pullrequests/31") {
                return (
                    200,
                    json!({"pullRequestId": 31, "title": "T", "status": "active",
                    "description": "Why", "mergeStatus": "conflicts",
                    "lastMergeSourceCommit": {"commitId": "abc"},
                    "repository": {"project": {"id": "p-1"}},
                    "reviewers": [
                        {"id": "u1", "displayName": "Jo", "vote": 5},
                        {"id": "u2", "displayName": "Sam", "vote": 0, "isRequired": true},
                        {"id": "g1", "displayName": "Team", "vote": 5, "isContainer": true}]}),
                );
            }
            if forbidden {
                return (403, json!({"message": "no"}));
            }
            if request.path.ends_with("/_apis/policy/evaluations") {
                let build =
                    json!({"id": "0609b952-1397-4640-95ec-e00a01b2c241", "displayName": "Build"});
                return (
                    200,
                    json!({"value": [
                        {"status": "rejected", "context": {"buildId": 7, "lastMergeSourceCommitId": "abc"},
                         "configuration": {"isEnabled": true, "type": build, "settings": {"displayName": "PR build"}}},
                        {"status": "approved", "context": {"buildId": 6, "lastMergeSourceCommitId": "old",
                            "buildDefinitionName": "nightly"},
                         "configuration": {"isEnabled": true, "type": build, "settings": {}}},
                        {"status": "queued", "configuration": {"isEnabled": true, "type":
                            {"id": "fa4e907d-c16b-4a4c-9dfa-4906e5d171dd", "displayName": "Minimum number of reviewers"}}}
                    ]}),
                );
            }
            (
                200,
                json!({"value": [
                    {"state": "failed", "context": {"name": "PR build"},
                     "targetUrl": "https://dev.azure.com/contoso/P/_build/results?buildId=7&view=results"},
                    {"state": "succeeded", "context": {"name": "scan"}, "targetUrl": null}
                ]}),
            )
        })
    };
    let (service, seen) = fake(reply(false)).await;
    let pr = service.parse(ADO_PR, None).unwrap();
    let details = service.pull_request(&pr).await.unwrap();
    assert_eq!(details.body.as_deref(), Some("Why"));
    assert_eq!(details.mergeable, Some(Mergeable::Conflicts));
    assert_eq!(details.review_decision, Some(Decision::ReviewRequired));
    let reviews = details.reviews.unwrap();
    assert_eq!((reviews.len(), reviews[0].id.as_str()), (1, "u1:5"));
    let checks = details.checks.unwrap();
    assert_eq!(
        (checks.total, checks.failed, checks.pending),
        (3, 1, 1),
        "one build is not counted twice, and an old commit's is still to come: {checks:?}"
    );
    assert_eq!(checks.failing[0].name, "PR build");
    assert!(
        checks.failing[0]
            .url
            .as_ref()
            .unwrap()
            .ends_with("/_build/results?buildId=7")
    );
    let seen = seen.lock().unwrap();
    let policies = seen
        .iter()
        .find(|s| s.path.ends_with("/evaluations"))
        .unwrap();
    assert_eq!(
        policies.path,
        "/azure/contoso/Fabrikam%20Fiber/_apis/policy/evaluations"
    );
    assert!(
        policies
            .query
            .contains("artifactId=vstfs%3A%2F%2F%2FCodeReview%2FCodeReviewId%2Fp-1%2F31"),
        "{}",
        policies.query
    );
    drop(seen);

    let (service, _) = fake(reply(true)).await;
    let details = service.pull_request(&pr).await.unwrap();
    assert!(details.checks.is_none() && details.reviews.is_some());
}

#[tokio::test]
async fn azure_writes_reply_resolve_and_find_by_branch() {
    let (service, seen) = fake(Arc::new(|request| match request.method.as_str() {
        "GET" => (
            200,
            json!({"value": [{"pullRequestId": 31, "title": "Feature",
            "status": "active", "isDraft": false, "sourceRefName": "refs/heads/feature/x",
            "targetRefName": "refs/heads/main", "createdBy": {"displayName": "DJ"}}]}),
        ),
        "POST" => (
            200,
            json!({"id": 2, "author": {"displayName": "DJ"}, "content": "Fixed"}),
        ),
        _ => (200, json!({"id": 1, "status": "fixed"})),
    }))
    .await;
    let pr = service.parse(ADO_PR, None).unwrap();
    let found = with_provider!(service, Kind::AzureDevops, |p| {
        super::GitProvider::for_branch(p, &pr.repo, "feature/x").await
    })
    .unwrap()
    .unwrap();
    assert_eq!(
        (found.number, found.state, found.source_branch.as_str()),
        (31, State::Open, "feature/x")
    );
    assert_eq!(found.url, ADO_PR);
    let reply = service.reply(&pr, "1", "Fixed").await.unwrap();
    assert_eq!(reply.id, "2");
    service.set_resolved(&pr, "1", true).await.unwrap();
    assert!(service.reply(&pr, "1/../2", "x").await.is_err());
    let seen = seen.lock().unwrap();
    assert!(
        seen[0]
            .query
            .contains("searchCriteria.sourceRefName=refs%2Fheads%2Ffeature%2Fx")
    );
    assert!(
        seen[1]
            .path
            .ends_with("/pullrequests/31/threads/1/comments")
    );
    assert_eq!(seen[1].body["content"], "Fixed");
    assert_eq!(seen[2].method, "PATCH");
    assert_eq!(seen[2].body, json!({"status": "fixed"}));
}

#[test]
fn the_deepest_project_owns_a_directory() {
    let config = json!({"projects": {
        "/work/mono": {"git": {"provider": "azure-devops", "remote": "upstream"}},
        "/work/mono/tools": {"git": {"provider": "github"}},
        "/work/monolith": {"git": {"provider": "github"}},
    }});
    let tools = project_git(&config, std::path::Path::new("/work/mono/tools/cli"));
    assert_eq!(tools.provider, Some(Kind::Github));
    assert_eq!(
        tools.project.as_ref().map(ProjectPath::as_str),
        Some("/work/mono/tools")
    );
    let mono = project_git(&config, std::path::Path::new("/work/mono/web/"));
    assert_eq!(
        (mono.provider, mono.remote.as_deref()),
        (Some(Kind::AzureDevops), Some("upstream"))
    );
    assert_eq!(
        project_git(&config, std::path::Path::new("/work/other")).project,
        None
    );
}

pub(crate) fn git(dir: &std::path::Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(status.status.success(), "git {args:?}");
}

#[tokio::test]
async fn detection_reads_remotes_branch_and_project_choice() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    git(repo, &["remote", "add", "origin", "git@github.com:o/r.git"]);
    git(
        repo,
        &[
            "remote",
            "add",
            "upstream",
            "https://dev.azure.com/contoso/P/_git/r",
        ],
    );
    git(repo, &["checkout", "-q", "-b", "feature/links"]);
    let (service, _) = fake(Arc::new(|_| (200, json!({})))).await;
    let detected = service.detect(repo).await.unwrap();
    assert_eq!(detected.branch.as_deref(), Some("feature/links"));
    let found = detected.repo.unwrap();
    assert_eq!((found.kind, found.display()), (Kind::Github, "o/r".into()));
    let wire = super::Detected {
        repo: None,
        ..service.detect(repo).await.unwrap()
    }
    .wire();
    assert_eq!(wire["candidates"], json!(["github", "azure-devops"]));
}

#[test]
fn a_resolved_windows_path_is_in_its_project() {
    let config = json!({"projects": {
        r"C:\work\app": {"git": {"provider": "github"}},
        r"\\host\share\app": {"git": {"provider": "gitlab"}},
    }});
    for (folder, provider) in [
        (r"\\?\C:\work\app", Some(Kind::Github)),
        (r"\\?\C:\work\app\web", Some(Kind::Github)),
        (r"\\?\UNC\host\share\app\web", Some(Kind::Gitlab)),
        (r"\\?\C:\work\apple", None),
    ] {
        let found = project_git(&config, std::path::Path::new(folder));
        assert_eq!(found.provider, provider, "{folder}");
    }
}

/// "Automatic" is saved as nothing, and holds for a repository in a folder
/// that has a choice, in its worktrees too.
#[tokio::test]
async fn a_repository_left_on_automatic_takes_no_choice_from_above() {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let key = |path: &str| paths::git_argument(&root.join(path)).unwrap();
    let repo = root.join("group/app");
    std::fs::create_dir_all(repo.join("web")).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "Test"]);
    git(&repo, &["config", "user.email", "test@example.com"]);
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "start"]);
    let url = "https://github.com/me/app.git";
    git(&repo, &["remote", "add", "origin", url]);
    let tree = key("group/tree");
    git(&repo, &["worktree", "add", "-q", "-b", "wks/1", &tree]);
    let config = root.join("config.yaml");
    let projects = json!({"projects": {
        key("group"): {"git": {"provider": "azure-devops"}},
        key("group/app"): {"lastOpened": 1},
        key("group/app/web"): {"lastOpened": 2},
    }});
    std::fs::write(&config, projects.to_string()).unwrap();
    let config = Arc::new(Config::open(config));
    let service = Service::new(config, None, Arc::new(Links::memory()), None);
    for folder in ["group/app", "group/app/web", "group/tree"] {
        let found = service.detect(&root.join(folder)).await.unwrap();
        assert_eq!(found.settings.provider, None, "{folder}");
        assert_eq!(found.repo.unwrap().display(), "me/app", "{folder}");
    }
}

/// Worktrees live outside the project's folder, and only the project's
/// settings say that a GitHub Enterprise address is GitHub.
#[tokio::test]
async fn a_worktree_has_its_projects_git_settings() {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let at = |path: &str| root.join(path);
    let key = |path: &str| paths::git_argument(&at(path)).unwrap();
    let main = at("code/app");
    std::fs::create_dir_all(main.join("web")).unwrap();
    std::fs::write(main.join("web/index.html"), "").unwrap();
    git(&main, &["init", "-q", "-b", "main"]);
    git(&main, &["config", "user.name", "Test"]);
    git(&main, &["config", "user.email", "test@example.com"]);
    git(&main, &["add", "."]);
    git(&main, &["commit", "-q", "-m", "start"]);
    for (name, repo) in [("origin", "me/app"), ("team", "team/app")] {
        let url = format!("https://ghe.example.com/{repo}.git");
        git(&main, &["remote", "add", name, &url]);
    }
    git(
        &main,
        &["worktree", "add", "-q", "-b", "wks/1", &key("trees/1")],
    );
    for new in ["trees/1/new", "trees/1/web/new"] {
        std::fs::create_dir(at(new)).unwrap();
    }
    std::fs::create_dir(at("code/app/docs")).unwrap();
    let tree = key("code/app/.claude/3");
    git(&main, &["worktree", "add", "-q", "-b", "wks/3", &tree]);
    let tree = key("trees/2");
    git(&main, &["worktree", "add", "-q", "-b", "wks/2", &tree]);
    // A clone of the same server that no project covers.
    let other = at("code/other");
    std::fs::create_dir_all(&other).unwrap();
    git(&other, &["init", "-q", "-b", "main"]);
    let url = "https://ghe.example.com/me/other.git";
    git(&other, &["remote", "add", "origin", url]);

    let config = root.join("config.yaml");
    let projects = json!({"projects": {
        key("code/app"): {"git": {"provider": "github", "remote": "team"}},
        key("code/app/web"): {"git": {"provider": "github", "remote": "origin"}},
        // The app notes where sessions were started, which chooses nothing.
        key("code/app/docs"): {"lastOpened": 3},
        key("trees"): {"lastOpened": 1},
        key("trees/1"): {"lastOpened": 2},
        // A worktree can have a choice of its own.
        key("trees/2"): {"git": {"provider": "github", "remote": "origin"}},
    }});
    std::fs::write(&config, projects.to_string()).unwrap();
    let config = Arc::new(Config::open(config));
    let service = Service::new(config, None, Arc::new(Links::memory()), None);
    for (folder, project, repo) in [
        ("code/app", "code/app", "team/app"),
        ("trees/1", "code/app", "team/app"),
        ("trees/1/web", "code/app/web", "me/app"),
        // Only this worktree has these folders.
        ("trees/1/new", "code/app", "team/app"),
        ("trees/1/web/new", "code/app/web", "me/app"),
        ("trees/2", "trees/2", "me/app"),
        ("code/app/docs", "code/app", "team/app"),
        // A worktree inside the project's folder is no other place in it.
        ("code/app/.claude/3", "code/app", "team/app"),
        ("code/app/.claude/3/web", "code/app/web", "me/app"),
    ] {
        let found = service.detect(&at(folder)).await.unwrap();
        assert_eq!(found.settings.provider, Some(Kind::Github), "{folder}");
        assert_eq!(
            found.settings.project.as_ref().map(ProjectPath::as_str),
            Some(key(project).as_str()),
            "{folder}"
        );
        assert_eq!(found.repo.unwrap().display(), repo, "{folder}");
    }
    let found = service.detect(&other).await.unwrap();
    assert_eq!((found.settings.project, found.repo), (None, None));

    // A folder that only says it is a worktree of the project is not one:
    // its own files say where its remotes are.
    let forged = at("forged");
    std::fs::create_dir_all(forged.join("fake")).unwrap();
    std::fs::write(forged.join(".git"), "gitdir: fake\n").unwrap();
    std::fs::write(forged.join("fake/gitdir"), "../.git\n").unwrap();
    for space in ["", " "] {
        let common = format!("{space}{}\n", key("code/app/.git"));
        std::fs::write(forged.join("fake/commondir"), common).unwrap();
        assert_eq!(service.project_git(&forged), ProjectGit::default());
    }
}

#[test]
fn pr_queries_drop_search_qualifiers() {
    use super::PrQuery;
    assert_eq!(PrQuery::parse("#"), PrQuery::Recent);
    assert_eq!(PrQuery::parse("!0042"), PrQuery::Number(42));
    assert_eq!(
        PrQuery::parse("fix repo:other/secret \"login\""),
        PrQuery::Text("fix repo other secret login".into())
    );
    assert_eq!(
        PrQuery::parse("-draft OR (NOT x) and y"),
        PrQuery::Text("draft x y".into())
    );
    assert_eq!(PrQuery::parse("OR"), PrQuery::Recent);
}

/// The inbox keeps a row whose checks the token may not read, without
/// calling them none; one that has none says so.
#[tokio::test]
async fn github_rows_do_not_call_unread_checks_none() {
    let (service, _) = fake(Arc::new(|_| {
        let row = |number: u64| {
            json!({"id": "PR", "number": number, "title": "T", "state": "OPEN", "isDraft": false,
                "url": format!("https://github.com/o/r/pull/{number}"), "headRefName": "f",
                "baseRefName": "main", "author": {"login": "dj"},
                "repository": {"nameWithOwner": "o/r"},
                "commits": {"nodes": [{"commit": {"oid": "c", "statusCheckRollup": null}}]}})
        };
        (200, json!({"data": {"search": {"pageInfo": {"hasNextPage": false}, "nodes": [row(1), row(2)]}},
            "errors": [{"type": "FORBIDDEN", "message": "Resource not accessible by personal access token",
                "path": ["search", "nodes", 1, "commits", "nodes", 0, "commit", "statusCheckRollup"]}]}))
    }))
    .await;
    let repo = service
        .parse("https://github.com/o/r/pull/1", None)
        .unwrap()
        .repo;
    let listed = with_provider!(&service, Kind::Github, |p| {
        super::GitProvider::inbox(p, std::slice::from_ref(&repo)).await
    })
    .unwrap();
    assert_eq!(
        listed.mine[0].checks.as_ref().map(|c| c.state),
        Some(CheckState::None)
    );
    assert_eq!(listed.mine[1].number, 2);
    assert!(listed.mine[1].checks.is_none());
}

#[tokio::test]
async fn github_search_stays_in_the_repository_and_finds_numbers_exactly() {
    let (service, seen) = fake(Arc::new(|request| {
        let pr = |number: u64, title: &str| {
            json!({"id": "PR", "number": number, "title": title, "url": "https://github.com/o/r/pull/1",
                "state": "OPEN", "isDraft": false, "headRefName": "f", "baseRefName": "main",
                "author": {"login": "dj"}, "repository": {"nameWithOwner": "O/r"}})
        };
        if query_text(request).contains("search(") {
            let mut elsewhere = pr(13, "Login elsewhere");
            elsewhere["repository"]["nameWithOwner"] = json!("x/y");
            (200, json!({"data": {"search": {"nodes": [pr(12, "Login page"), pr(120, "Other"), elsewhere, {}]}}}))
        } else {
            (200, json!({"data": {"repository": {"pullRequest": pr(1, "Exact")}}}))
        }
    }))
    .await;
    let repo = service
        .parse("https://github.com/o/r/pull/1", None)
        .unwrap()
        .repo;
    let search = |query: &str| {
        let query = super::PrQuery::parse(query);
        let (service, repo) = (&service, &repo);
        async move {
            with_provider!(service, Kind::Github, |p| {
                super::GitProvider::search(p, repo, &query, 10).await
            })
            .unwrap()
        }
    };
    let found = search("login repo:x/y").await;
    let numbers: Vec<u64> = found.iter().map(|pr| pr.number).collect();
    assert_eq!(numbers, [12, 120], "GitHub already matched the words");
    let found = search("12").await;
    let numbers: Vec<u64> = found.iter().map(|pr| pr.number).collect();
    assert_eq!(numbers, [12, 120]);
    let found = search("1").await;
    let numbers: Vec<u64> = found.iter().map(|pr| pr.number).collect();
    assert_eq!(
        numbers,
        [1, 12, 120],
        "#1 itself is looked up and comes first"
    );
    let newest = super::PrQuery::Newest;
    let found = with_provider!(&service, Kind::Github, |p| {
        super::GitProvider::search(p, &repo, &newest, 50).await
    })
    .unwrap();
    assert_eq!(found.len(), 2);
    let seen = seen.lock().unwrap();
    assert_eq!(
        seen.last().unwrap().body["variables"]["q"],
        "repo:o/r is:pr is:open sort:created-desc"
    );
    assert_eq!(
        seen[0].body["variables"]["q"],
        "repo:o/r is:pr sort:updated-desc in:title login repo x y"
    );
}

#[tokio::test]
async fn azure_search_filters_recent_and_looks_numbers_up() {
    let (service, seen) = fake(Arc::new(|request| {
        if request.path.ends_with("/pullrequests") {
            (
                200,
                json!({"value": [
                    {"pullRequestId": 31, "title": "Fix login", "status": "active"},
                    {"pullRequestId": 7, "title": "Docs", "status": "completed"}
                ]}),
            )
        } else {
            let id: u64 = request.path.rsplit('/').next().unwrap().parse().unwrap();
            let name = if id == 6 { "other-repo" } else { "web" };
            (
                200,
                json!({"pullRequestId": id, "title": "Old one", "status": "abandoned",
                    "repository": {"name": name}}),
            )
        }
    }))
    .await;
    let repo = service.parse(ADO_PR, None).unwrap().repo;
    let search = |query: &str| {
        let query = super::PrQuery::parse(query);
        let (service, repo) = (&service, &repo);
        async move {
            with_provider!(service, Kind::AzureDevops, |p| {
                super::GitProvider::search(p, repo, &query, 10).await
            })
            .unwrap()
        }
    };
    assert_eq!(search("LOGIN").await[0].number, 31);
    assert_eq!(search("").await.len(), 2);
    let exact = search("5").await;
    assert_eq!((exact[0].number, exact[0].state), (5, State::Closed));
    assert!(
        search("6").await.is_empty(),
        "another repository's pull request"
    );
    let seen = seen.lock().unwrap();
    assert!(seen[0].query.contains("searchCriteria.status=all"));
    assert!(seen.iter().any(|s| s.path.ends_with("/pullrequests/5")));
}
