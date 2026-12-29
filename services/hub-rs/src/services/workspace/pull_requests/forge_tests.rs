//! GitLab and Gitea pull requests against stand-ins that answer as the real
//! servers in `live_tests.rs` were seen to.
use super::{
    Service,
    links::Links,
    model::{CheckState, Decision, Mergeable, State},
    remote::Kind,
};
use crate::services::{
    shell::config::Config,
    workspace::tickets::{
        jira::Api,
        tests::{Reply, Seen, rest},
    },
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

pub(super) struct Desk {
    pub(super) service: Service,
    pub(super) seen: Arc<Mutex<Vec<Seen>>>,
    pub(super) site: String,
    _dir: tempfile::TempDir,
}

pub(super) async fn desk(
    kind: Kind,
    answer: impl Fn(&str, &str) -> Value + Send + Sync + 'static,
) -> Desk {
    let reply: Reply = Arc::new(move |seen| match answer(&seen.method, &seen.path) {
        Value::Null => (404, json!({"message": "404 Not found"})),
        value => (200, value),
    });
    let (_, seen, site) = rest(Api::Server, &[], reply).await;
    let dir = tempfile::tempdir().unwrap();
    let token = dir.path().join("token");
    std::fs::write(&token, "secret\n").unwrap();
    let path = dir.path().join("config.yaml");
    let config = json!({"gitServers": {kind.id(): {"site": site, "tokenFile": token}}});
    std::fs::write(&path, config.to_string()).unwrap();
    let config = Arc::new(Config::open(path));
    Desk {
        service: Service::new(config, None, Arc::new(Links::memory()), None),
        seen,
        site,
        _dir: dir,
    }
}

#[tokio::test]
async fn a_merge_request_is_read_and_answered_as_text() {
    let discussion = "6a9c1750b37d513a43987b574953fceb50b03ce7";
    let desk = desk(Kind::Gitlab, move |method, path| {
        let rest = path
            .strip_prefix("/api/v4/projects/team%2Fsub%2Fapp")
            .unwrap_or_default();
        let note = json!({"id": 5, "body": "Sure", "author": {"username": "dj"}, "created_at": "2026-12-28T16:00:00Z"});
        match (method, rest) {
            ("GET", "/merge_requests/3") => json!({"iid": 3, "title": "Draft: Fix", "draft": true,
                "state": "opened", "description": "Why", "author": {"username": "dj"},
                "source_branch": "fix", "target_branch": "main", "sha": "abc1234",
                "merge_status": "can_be_merged", "detailed_merge_status": "draft_status", "has_conflicts": false}),
            ("GET", "/repository/commits/abc1234/statuses") => json!([
                {"name": "lint", "status": "failed", "target_url": "https://ci.example/1"},
                {"name": "build", "status": "success"}]),
            ("GET", "/merge_requests/3/approvals") => json!({"approvals_left": 1, "approved_by": []}),
            ("GET", "/merge_requests/3/reviewers") => json!([{"user": {"username": "rev"}, "state": "requested_changes"}]),
            ("POST", path) if path.ends_with("/notes") => note,
            _ => Value::Null,
        }
    })
    .await;
    let url = format!("{}/team/sub/app/-/merge_requests/3", desk.site);
    let pr = desk.service.parse(&url, None).unwrap();
    let read = desk.service.pull_request(&pr).await.unwrap();
    assert_eq!((read.state, read.author.as_str()), (State::Draft, "dj"));
    assert_eq!(read.url, url);
    assert_eq!(read.mergeable, Some(Mergeable::Clean));
    assert_eq!(read.review_decision, Some(Decision::ChangesRequested));
    let checks = read.checks.unwrap();
    assert_eq!(checks.state, CheckState::Failing);
    assert_eq!(checks.failing[0].name, "lint");

    desk.service
        .reply(&pr, discussion, "Sure\n/merge")
        .await
        .unwrap();
    let odd = desk.service.reply(&pr, "../../approve", "x").await;
    assert!(odd.is_err(), "a thread is an id, never a path");
    let seen = desk.seen.lock().unwrap();
    let posts: Vec<_> = seen.iter().filter(|s| s.method == "POST").collect();
    assert_eq!(posts.len(), 1);
    let body = posts[0].body["body"].as_str().unwrap();
    assert!(
        !body.lines().any(|l| l.trim_start().starts_with('/')),
        "{body}"
    );
    assert!(seen.iter().all(|s| s.auth == "Bearer secret"));
}

#[tokio::test]
async fn a_gitea_pull_request_is_read_with_its_reviews() {
    let desk = desk(Kind::Gitea, |_, path| {
        match path.strip_prefix("/api/v1/repos/team/app").unwrap_or_default() {
            "/pulls/3" => json!({"number": 3, "title": "Fix", "state": "open", "draft": false,
                "body": "Why", "user": {"login": "dj"}, "mergeable": true, "merged": false,
                "head": {"ref": "fix", "sha": "abc1234"}, "base": {"ref": "main"}}),
            "/pulls/3/reviews" => json!([{"id": 1, "state": "APPROVED", "body": "Good",
                "user": {"login": "rev"}, "comments_count": 0, "submitted_at": "2026-12-28T16:00:00Z"}]),
            "/commits/abc1234/status" => json!({"total_count": 1, "statuses": [
                {"context": "build", "status": "success"}]}),
            _ => Value::Null,
        }
    })
    .await;
    let url = format!("{}/team/app/pulls/3", desk.site);
    let pr = desk.service.parse(&url, None).unwrap();
    let read = desk.service.pull_request(&pr).await.unwrap();
    assert_eq!(
        (read.state, read.mergeable),
        (State::Open, Some(Mergeable::Clean))
    );
    assert_eq!(read.review_decision, Some(Decision::Approved));
    assert_eq!(read.checks.unwrap().state, CheckState::Passing);
}

/// Anyone can write an address: the token goes to the configured site only.
#[tokio::test]
async fn a_token_is_not_sent_to_a_server_nobody_configured() {
    let desk = desk(Kind::Gitea, |_, _| Value::Null).await;
    let (_, stranger, site) = rest(Api::Server, &[], Arc::new(|_| (200, json!({})))).await;
    for (path, hint) in [
        ("team/app/pulls/3", Kind::Gitea),
        ("team/app/-/merge_requests/3", Kind::Gitlab),
    ] {
        if let Ok(pr) = desk.service.parse(&format!("{site}/{path}"), Some(hint)) {
            assert!(desk.service.pull_request(&pr).await.is_err());
            assert!(desk.service.comment(&pr, "hi").await.is_err());
        }
    }
    assert!(stranger.lock().unwrap().is_empty());
    assert!(desk.seen.lock().unwrap().is_empty());
}
