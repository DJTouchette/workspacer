//! `pr.inbox` and `pr.submitReview` against a local stand-in for GitHub and
//! Azure DevOps.
use super::super::inbox::inbox;
use super::super::tests::{Seen, fake, git, query_text};
use super::*;
use std::{path::Path, sync::Mutex};

const HEAD: &str = "1111111111111111111111111111111111111111";
const MOVED: &str = "2222222222222222222222222222222222222222";
const GITHUB: &str = "https://github.com/o/r/pull/7";
const AZURE: &str = "https://dev.azure.com/org/proj/_git/app/pullrequest/9";

pub(crate) fn caller() -> Caller {
    Caller {
        call_id: 1,
        activity_seq: 0,
        federated: false,
        connection_id: 1,
        authenticated_host: true,
        trusted: true,
        scope: "operator".into(),
        plugin_id: String::new(),
        token_id: "owner".into(),
        relay_scope: None,
        shows_browsers: false,
        decider: None,
        hub_service: false,
    }
}

fn params(url: &str, verdict: &str, body: &str, id: &str) -> Submit {
    serde_json::from_value(json!({
        "url": url, "verdict": verdict, "body": body, "commit": HEAD, "requestId": id,
    }))
    .unwrap()
}

fn target(head: &str) -> Value {
    json!({"data": {"repository": {"pullRequest": {"id": "PR_7", "headRefOid": head}}}})
}

/// Everything sent that could change something.
fn writes(seen: &Arc<Mutex<Vec<Seen>>>) -> Vec<(String, Value)> {
    seen.lock()
        .unwrap()
        .iter()
        .filter(|s| {
            query_text(s).starts_with("mutation")
                || matches!(&*s.method, "PUT" | "PATCH")
                || (s.method == "POST" && s.path.ends_with("/threads"))
        })
        .map(|s| (format!("{} {}", s.method, s.path), s.body.clone()))
        .collect()
}

#[tokio::test]
async fn only_the_server_owner_may_submit() {
    let (service, seen) = fake(Arc::new(|_| (200, target(HEAD)))).await;
    let service = Arc::new(service);
    let owner = caller();
    let refused = [
        // A session's token: operator scope, not the owner's connection.
        // The hub's own services act for agents.
        Caller {
            hub_service: true,
            ..owner.clone()
        },
        // A device's right counts only with its own full trust.
        Caller {
            authenticated_host: false,
            trusted: false,
            decider: Some("iPhone".into()),
            ..owner.clone()
        },
        Caller {
            authenticated_host: false,
            federated: true,
            decider: Some("iPhone".into()),
            ..owner.clone()
        },
        Caller {
            authenticated_host: false,
            trusted: false,
            ..owner.clone()
        },
        // The same with the facade's trust.
        Caller {
            authenticated_host: false,
            ..owner.clone()
        },
        Caller {
            authenticated_host: false,
            trusted: false,
            scope: "view".into(),
            ..owner.clone()
        },
        Caller {
            authenticated_host: false,
            trusted: false,
            scope: "triage".into(),
            ..owner.clone()
        },
        Caller {
            scope: "view".into(),
            ..owner.clone()
        },
        Caller {
            trusted: false,
            ..owner.clone()
        },
        Caller {
            plugin_id: "someone.plugin".into(),
            ..owner.clone()
        },
    ];
    for caller in refused {
        let label = format!("{caller:?}");
        let error = submit(service.clone(), caller, params(GITHUB, "approve", "", "a"))
            .await
            .expect_err(&label);
        assert!(error.to_string().contains("server owner"), "{error}");
    }
    assert!(seen.lock().unwrap().is_empty(), "nothing was even read");
}

#[tokio::test]
async fn a_github_review_names_the_commit_and_is_sent_once() {
    let (service, seen) = fake(Arc::new(|request| {
        if query_text(request).starts_with("mutation") {
            (
                200,
                json!({"data": {"addPullRequestReview": {"pullRequestReview": {"id": "R"}}}}),
            )
        } else {
            (200, target(HEAD))
        }
    }))
    .await;
    let service = Arc::new(service);
    for _ in 0..2 {
        let result = submit(
            service.clone(),
            caller(),
            params(GITHUB, "request-changes", " Fix it \n", "once"),
        )
        .await
        .unwrap();
        assert_eq!(result, json!({"status": "submitted"}));
    }
    let writes = writes(&seen);
    assert_eq!(writes.len(), 1, "the same request id is one review");
    let sent = &writes[0].1["variables"];
    assert_eq!(
        sent,
        &json!({"pr": "PR_7", "commit": HEAD, "event": "REQUEST_CHANGES", "body": "Fix it",
            "threads": null})
    );
}

#[tokio::test]
async fn a_moved_head_or_an_empty_text_sends_nothing() {
    let (service, seen) = fake(Arc::new(|_| (200, target(MOVED)))).await;
    let service = Arc::new(service);
    let result = submit(
        service.clone(),
        caller(),
        params(GITHUB, "approve", "", "a"),
    )
    .await
    .unwrap();
    assert_eq!(result, json!({"status": "moved", "head": MOVED}));
    for verdict in ["comment", "request-changes"] {
        submit(
            service.clone(),
            caller(),
            params(GITHUB, verdict, "  ", "b"),
        )
        .await
        .unwrap_err();
    }
    let mut short = params(GITHUB, "approve", "", "c");
    short.commit = "1111111".into();
    submit(service.clone(), caller(), short).await.unwrap_err();
    assert!(writes(&seen).is_empty());
}

#[tokio::test]
async fn a_lost_answer_is_uncertain_and_a_refusal_is_an_error() {
    for (status, reply, uncertain) in [
        (502, json!("bad gateway"), true),
        (
            200,
            json!({"data": null, "errors": [{"message": "Something went wrong"}]}),
            true,
        ),
        (200, json!({"data": {"addPullRequestReview": null}}), true),
        (
            200,
            json!({"errors": [{"type": "UNPROCESSABLE", "message": "Can not approve your own pull request"}]}),
            false,
        ),
        (403, json!({"message": "Forbidden"}), false),
    ] {
        let (service, seen) = fake(Arc::new({
            let reply = reply.clone();
            move |request| {
                if query_text(request).starts_with("mutation") {
                    (status, reply.clone())
                } else {
                    (200, target(HEAD))
                }
            }
        }))
        .await;
        let result = submit(
            Arc::new(service),
            caller(),
            params(GITHUB, "approve", "", "a"),
        )
        .await;
        if uncertain {
            assert_eq!(result.unwrap()["status"], "uncertain", "{reply}");
        } else {
            result.expect_err("a refusal");
        }
        assert_eq!(writes(&seen).len(), 1, "never sent again: {reply}");
    }
}

fn azure_node(head: &str) -> Value {
    json!({"pullRequestId": 9, "status": "active", "title": "T", "sourceRefName": "refs/heads/f",
        "targetRefName": "refs/heads/main", "createdBy": {"id": "author", "displayName": "Ann"},
        "creationDate": "2026-12-01T10:00:00Z",
        "repository": {"name": "app", "project": {"id": "P", "name": "proj"}},
        "reviewers": [{"id": "ME", "displayName": "Me", "vote": 0}],
        "lastMergeSourceCommit": {"commitId": head}})
}

#[tokio::test]
async fn an_azure_review_is_a_comment_then_a_vote() {
    for (verdict, vote, status) in [("approve", 10, "closed"), ("request-changes", -5, "active")] {
        let (service, seen) = fake(Arc::new(|request| match &*request.method {
            "PUT" => (200, json!({"vote": 10})),
            "POST" => (200, json!({"id": 3, "comments": [{"id": 1}]})),
            _ if request.path.ends_with("connectionData") => {
                (200, json!({"authenticatedUser": {"id": "ME"}}))
            }
            _ => (200, azure_node(HEAD)),
        }))
        .await;
        let result = submit(
            Arc::new(service),
            caller(),
            params(AZURE, verdict, "Reasons", "a"),
        )
        .await
        .unwrap();
        assert_eq!(result, json!({"status": "submitted"}));
        let writes = writes(&seen);
        assert_eq!(writes.len(), 2);
        assert_eq!(writes[0].1["comments"][0]["content"], "Reasons");
        assert_eq!(writes[0].1["status"], status);
        assert!(
            writes[1].0.ends_with("/pullrequests/9/reviewers/ME"),
            "{}",
            writes[1].0
        );
        assert_eq!(writes[1].1["vote"], vote);
    }
}

#[tokio::test]
async fn an_azure_comment_without_its_vote_says_so() {
    let (service, _) = fake(Arc::new(|request| match &*request.method {
        "PUT" => (403, json!({"message": "You may not vote"})),
        "POST" => (200, json!({"id": 3, "comments": [{"id": 1}]})),
        _ if request.path.ends_with("connectionData") => {
            (200, json!({"authenticatedUser": {"id": "ME"}}))
        }
        _ => (200, azure_node(HEAD)),
    }))
    .await;
    let result = submit(
        Arc::new(service),
        caller(),
        params(AZURE, "approve", "Fine", "a"),
    )
    .await
    .unwrap();
    assert_eq!(result["status"], "comment-only");
    assert!(result["message"].as_str().unwrap().contains("may not vote"));
}

#[tokio::test]
async fn two_reviews_of_one_pull_request_are_not_sent_at_once() {
    let (service, _) = fake(Arc::new(|_| (200, target(HEAD)))).await;
    let service = Arc::new(service);
    service.submissions.begin(GITHUB);
    let error = submit(
        service.clone(),
        caller(),
        params(GITHUB, "approve", "", "a"),
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("already being submitted"));
}

/// Asking what became of a review never sends one.
#[tokio::test]
async fn a_review_can_be_asked_after_without_sending_it() {
    let (service, seen) = fake(Arc::new(|_| (200, target(HEAD)))).await;
    let service = Arc::new(service);
    let ask = |id: &str| {
        let mut params = params(GITHUB, "comment", "", id);
        params.check = true;
        submit(service.clone(), caller(), params)
    };
    assert_eq!(ask("a").await.unwrap()["status"], "unknown");
    let sent = submit(
        service.clone(),
        caller(),
        params(GITHUB, "approve", "", "a"),
    )
    .await;
    let count = writes(&seen).len();
    assert_eq!(ask("a").await.unwrap(), sent.unwrap());
    service.submissions.begin(GITHUB);
    assert_eq!(ask("b").await.unwrap()["status"], "sending");
    assert_eq!(writes(&seen).len(), count);
}

fn project(dir: &Path, name: &str, remotes: &[(&str, &str)]) -> String {
    let path = dir.join(name);
    std::fs::create_dir_all(&path).unwrap();
    git(&path, &["init", "-q", "-b", "main"]);
    for (remote, url) in remotes {
        git(&path, &["remote", "add", remote, url]);
    }
    path.to_str().unwrap().to_owned()
}

fn github_row(repo: &str, number: u64) -> Value {
    json!({"id": "PR", "number": number, "title": "Row", "state": "OPEN", "isDraft": number == 2,
        "url": format!("https://github.com/{repo}/pull/{number}"),
        "headRefName": "f", "baseRefName": "main", "headRefOid": HEAD,
        "createdAt": "2026-12-01T10:00:00Z", "author": {"login": "ann"},
        "reviewDecision": "REVIEW_REQUIRED", "repository": {"nameWithOwner": repo},
        "commits": {"nodes": [{"commit": {"oid": HEAD,
            "statusCheckRollup": {"state": "FAILURE", "contexts": {"totalCount": 4}}}}]}})
}

#[tokio::test]
async fn the_inbox_reads_each_sign_in_on_its_own() {
    let dir = tempfile::tempdir().unwrap();
    // A fork's checkout: the pull requests are in `upstream`.
    let one = project(
        dir.path(),
        "one",
        &[
            ("origin", "git@github.com:me/r.git"),
            ("upstream", "https://github.com/O/R.git"),
        ],
    );
    let two = project(dir.path(), "two", &[("origin", "https://github.com/o/r")]);
    let azure = project(
        dir.path(),
        "azure",
        &[("origin", "https://dev.azure.com/org/proj/_git/app")],
    );
    let gone = dir.path().join("gone").to_str().unwrap().to_owned();
    let folders = json!({"projects": [one, two, azure, gone, "relative"]});
    let (service, seen) = fake(Arc::new(|request| {
        if request.path.starts_with("/azure") {
            return (500, json!({"message": "Azure is down"}));
        }
        let rows = if request.body["variables"]["q"]
            .as_str()
            .unwrap()
            .contains("review-requested:@me")
        {
            json!([github_row("o/r", 1), github_row("elsewhere/x", 5)])
        } else {
            json!([github_row("me/r", 2)])
        };
        (
            200,
            json!({"data": {"search": {"pageInfo": {"hasNextPage": false}, "nodes": rows}}}),
        )
    }))
    .await;
    let found = inbox(&service, serde_json::from_value(folders).unwrap())
        .await
        .unwrap();
    let review = found["review"].as_array().unwrap();
    assert_eq!(
        review.len(),
        1,
        "another repository's rows are dropped: {found}"
    );
    assert_eq!(review[0]["projects"], json!([one, two]));
    assert_eq!(review[0]["checks"]["state"], "failing");
    assert_eq!(review[0]["createdAt"], "2026-12-01T10:00:00Z");
    assert_eq!(found["mine"][0]["state"], "draft");
    assert_eq!(found["mine"][0]["projects"], json!([one]));
    let sources = found["sources"].as_array().unwrap();
    assert_eq!(sources.len(), 2);
    assert_eq!(sources[0]["name"], "GitHub");
    assert!(sources[0].get("error").is_none());
    assert_eq!(sources[1]["name"], "Azure DevOps (org)");
    assert!(
        sources[1]["error"]
            .as_str()
            .unwrap()
            .contains("Azure is down")
    );
    assert!(writes(&seen).is_empty());
}

#[tokio::test]
async fn azure_lists_what_awaits_my_vote() {
    let dir = tempfile::tempdir().unwrap();
    let folder = project(
        dir.path(),
        "app",
        &[("origin", "git@ssh.dev.azure.com:v3/org/proj/app")],
    );
    let (service, _) = fake(Arc::new(|request| {
        if request.path.ends_with("connectionData") {
            return (200, json!({"authenticatedUser": {"id": "me"}}));
        }
        if !request.path.ends_with("/git/pullrequests") {
            return (404, json!({"message": "no checks here"}));
        }
        if request.query.contains("creatorId=me") {
            return (200, json!({"value": []}));
        }
        let mut voted = azure_node(HEAD);
        voted["pullRequestId"] = json!(10);
        voted["reviewers"][0]["vote"] = json!(10);
        let mut other = azure_node(HEAD);
        other["repository"]["name"] = json!("other");
        (200, json!({"value": [azure_node(HEAD), voted, other]}))
    }))
    .await;
    let found = inbox(
        &service,
        serde_json::from_value(json!({"projects": [folder]})).unwrap(),
    )
    .await
    .unwrap();
    let review = found["review"].as_array().unwrap();
    assert_eq!(review.len(), 1, "{found}");
    assert_eq!(review[0]["number"], 9);
    assert_eq!(review[0]["createdAt"], "2026-12-01T10:00:00Z");
    assert_eq!(found["mine"], json!([]));
}

#[tokio::test]
async fn a_review_is_found_only_in_a_clone_of_its_repository() {
    use crate::services::launch::review::ReviewSource;
    let dir = tempfile::tempdir().unwrap();
    let ours = project(
        dir.path(),
        "ours",
        &[
            ("origin", "git@github.com:me/r.git"),
            ("upstream", "https://github.com/O/r.git"),
            ("azure", "git@ssh.dev.azure.com:v3/org/proj/app"),
        ],
    );
    let other = project(dir.path(), "other", &[("origin", "https://github.com/x/y")]);
    let (service, _) = fake(Arc::new(|request| {
        if request.path.starts_with("/azure") {
            let mut node = azure_node(HEAD);
            node["forkSource"] = json!({"repository":
                {"name": "their app", "project": {"name": "Their Team"}}});
            return (200, node);
        }
        let row = github_row("o/r", 7);
        (200, json!({"data": {"repository": {"pullRequest": row}}}))
    }))
    .await;
    let find = |folder: &str, selection: Value| {
        let (service, folder) = (&service, std::path::PathBuf::from(folder));
        async move {
            let selection = serde_json::from_value(selection)?;
            service.find(&folder, &selection).await
        }
    };
    let found = find(&ours, json!({"url": GITHUB})).await.unwrap();
    assert_eq!(found.head.url, "https://github.com/O/r.git");
    assert_eq!(found.head.reference, "refs/pull/7/head");
    service.link("s", &found, HEAD, false).unwrap();
    let link = service.links.get("s").unwrap();
    assert_eq!(link.wire().unwrap()["role"], "review");
    assert_eq!(link.told.head.as_deref(), Some(HEAD));

    // A fork on Azure DevOps, reached over ssh as the clone's remote is.
    let fork = find(&ours, json!({"url": AZURE})).await.unwrap();
    assert_eq!(
        fork.head.url,
        "git@ssh.dev.azure.com:v3/org/Their%20Team/their%20app"
    );
    assert!(fork.head.reference.starts_with("refs/heads/"));

    let error = find(&other, json!({"url": GITHUB})).await.err().unwrap();
    assert!(error.to_string().contains("remote"), "{error}");
    for bad in [
        json!(GITHUB),
        json!({"url": GITHUB, "ref": "x"}),
        json!({"url": "https://example.com"}),
        json!({}),
    ] {
        assert!(find(&ours, bad.clone()).await.is_err(), "{bad}");
    }
}
