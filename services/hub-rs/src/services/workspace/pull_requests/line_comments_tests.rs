//! Line comments against local stand-ins for each provider.
use super::super::forge_tests::desk;
use super::super::review::{Submit, submit, tests::caller};
use super::super::tests::{fake, query_text};
use super::*;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

const HEAD: &str = "1111111111111111111111111111111111111111";

fn params(url: &str, verdict: &str, body: &str, comments: Value) -> Submit {
    serde_json::from_value(json!({"url": url, "verdict": verdict, "body": body,
        "commit": HEAD, "requestId": "r", "comments": comments}))
    .unwrap()
}

/// A new line, some removed ones, and an unchanged one of a moved file.
fn three() -> Value {
    json!([
        {"path": "a.rs", "side": "new", "line": 4, "body": " One \n"},
        {"path": "a.rs", "side": "old", "line": 9, "startLine": 7, "body": "Two"},
        {"path": "b.rs", "oldPath": "was.rs", "side": "new", "line": 3, "otherLine": 2,
         "startLine": 3, "body": "/approve"},
    ])
}

#[tokio::test]
async fn github_takes_them_inside_the_review() {
    let (service, seen) = fake(Arc::new(|request| {
        if query_text(request).starts_with("mutation") {
            (
                200,
                json!({"data": {"addPullRequestReview": {"pullRequestReview": {"id": "R"}}}}),
            )
        } else {
            (
                200,
                json!({"data": {"repository": {"pullRequest": {"id": "PR", "headRefOid": HEAD}}}}),
            )
        }
    }))
    .await;
    let url = "https://github.com/o/r/pull/7";
    let sent = submit(
        Arc::new(service),
        caller(),
        params(url, "comment", "", three()),
    )
    .await;
    assert_eq!(sent.unwrap(), json!({"status": "submitted"}));
    let seen = seen.lock().unwrap();
    let writes: Vec<_> = seen
        .iter()
        .filter(|s| query_text(s).starts_with("mutation"))
        .collect();
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].body["variables"]["body"], Value::Null);
    assert_eq!(
        writes[0].body["variables"]["threads"],
        json!([
            {"path": "a.rs", "line": 4, "side": "RIGHT", "body": "One"},
            {"path": "a.rs", "line": 9, "side": "LEFT", "startLine": 7, "startSide": "LEFT",
             "body": "Two"},
            {"path": "b.rs", "line": 3, "side": "RIGHT", "body": "/approve"},
        ])
    );
}

#[tokio::test]
async fn what_no_provider_could_place_is_refused_before_anything_is_sent() {
    let (service, seen) = fake(Arc::new(|_| (200, json!({})))).await;
    let service = Arc::new(service);
    let url = "https://github.com/o/r/pull/7";
    for wrong in [
        json!({"path": "", "side": "new", "line": 1, "body": "x"}),
        json!({"path": "/etc", "side": "new", "line": 1, "body": "x"}),
        json!({"path": "a", "side": "new", "line": 0, "body": "x"}),
        json!({"path": "a", "side": "new", "line": 1, "startLine": 2, "body": "x"}),
        json!({"path": "a", "side": "new", "line": 1, "body": "  "}),
    ] {
        let params = params(url, "approve", "", json!([wrong]));
        assert!(
            submit(service.clone(), caller(), params).await.is_err(),
            "{wrong}"
        );
    }
    // A request for changes says what to change.
    let bare = params(url, "request-changes", "", three());
    assert!(submit(service, caller(), bare).await.is_err());
    assert!(seen.lock().unwrap().is_empty());
}

/// The path and body of each `POST`; the two stand-ins record alike.
macro_rules! posts {
    ($seen:expr) => {
        $seen
            .lock()
            .unwrap()
            .iter()
            .filter(|s| s.method == "POST")
            .map(|s| (s.path.clone(), s.body.clone()))
            .collect::<Vec<(String, Value)>>()
    };
}

#[tokio::test]
async fn gitea_takes_them_inside_the_review() {
    let desk = desk(Kind::Gitea, |method, path| {
        match (method, path.rsplit('/').next().unwrap()) {
            ("POST", "reviews") => json!({"id": 1}),
            _ => json!({"number": 3, "head": {"sha": HEAD}}),
        }
    })
    .await;
    let url = format!("{}/team/app/pulls/3", desk.site);
    let sent = submit(
        Arc::new(desk.service),
        caller(),
        params(&url, "comment", "", three()),
    )
    .await;
    assert_eq!(sent.unwrap()["status"], "submitted");
    let posts = posts!(desk.seen);
    assert_eq!(posts.len(), 1);
    assert_eq!(
        posts[0].1["comments"],
        json!([
            {"path": "a.rs", "old_position": 0, "new_position": 4, "body": "One"},
            {"path": "a.rs", "old_position": 9, "new_position": 0,
             "body": "Lines 7 to 9:\n\nTwo"},
            {"path": "b.rs", "old_position": 0, "new_position": 3, "body": "/approve"},
        ])
    );
}

#[tokio::test]
async fn gitlab_takes_them_one_at_a_time_and_says_where_it_stopped() {
    let desk = desk(Kind::Gitlab, |method, path| {
        match (method, path.rsplit('/').next().unwrap()) {
            // The second one is refused.
            ("POST", "discussions") if ASKED.fetch_add(1, Ordering::SeqCst) == 1 => Value::Null,
            ("POST", "discussions") => json!({"id": "d"}),
            ("POST", _) => json!({"id": 5}),
            (_, "user") => json!({"username": "dj"}),
            _ => json!({"iid": 3, "sha": HEAD,
                "diff_refs": {"base_sha": "b", "start_sha": "s", "head_sha": HEAD}}),
        }
    })
    .await;
    let url = format!("{}/team/app/-/merge_requests/3", desk.site);
    let service = Arc::new(desk.service);
    let mut rows = three();
    let first = params(&url, "comment", "Overall", rows.clone());
    let sent = submit(service.clone(), caller(), first).await.unwrap();
    assert_eq!(
        (
            &sent["status"],
            &sent["posted"],
            &sent["total"],
            &sent["uncertain"]
        ),
        (&json!("partial"), &json!(1), &json!(3), &json!(false)),
        "{sent}"
    );
    // The rest, with the text last.
    rows.as_array_mut().unwrap().remove(0);
    let rest = serde_json::from_value(json!({"url": url, "verdict": "comment",
        "body": "Overall", "commit": HEAD, "requestId": "again", "comments": rows}))
    .unwrap();
    let sent = submit(service, caller(), rest).await.unwrap();
    assert_eq!(sent, json!({"status": "submitted"}));
    let posts = posts!(desk.seen);
    assert_eq!(posts.len(), 5);
    assert_eq!(
        posts[0].1,
        json!({"body": "One", "position": {"position_type": "text", "base_sha": "b",
            "start_sha": "s", "head_sha": HEAD, "old_path": "a.rs", "new_path": "a.rs",
            "new_line": 4}})
    );
    assert_eq!(posts[2].1["position"]["old_line"], 9);
    assert_eq!(posts[2].1["body"], "Lines 7 to 9:\n\nTwo");
    let moved = &posts[3].1;
    assert_eq!(
        (
            &moved["position"]["old_path"],
            &moved["position"]["old_line"],
            &moved["position"]["new_line"]
        ),
        (&json!("was.rs"), &json!(2), &json!(3))
    );
    // GitLab would carry this out as a command.
    assert!(!moved["body"].as_str().unwrap().starts_with('/'));
    assert!(posts[4].0.ends_with("/notes"));
}
static ASKED: AtomicUsize = AtomicUsize::new(0);

#[tokio::test]
async fn azure_ties_each_to_its_change_and_votes_last() {
    let (service, seen) = fake(Arc::new(|request| {
        let last = request.path.rsplit('/').next().unwrap();
        match (&*request.method, last) {
            ("PUT", _) => (200, json!({"vote": -5})),
            ("POST", _) => (200, json!({"id": 3})),
            (_, "connectionData") => (200, json!({"authenticatedUser": {"id": "ME"}})),
            (_, "iterations") => (
                200,
                json!({"value": [{"id": 1}, {"id": 2, "sourceRefCommit": {"commitId": HEAD}}]}),
            ),
            (_, "changes") => (
                200,
                json!({"changeEntries": [
                    {"changeTrackingId": 1, "item": {"path": "/a.rs"}},
                    {"changeTrackingId": 2, "item": {"path": "/b.rs"}}]}),
            ),
            _ => (
                200,
                json!({"pullRequestId": 9, "lastMergeSourceCommit": {"commitId": HEAD}}),
            ),
        }
    }))
    .await;
    let service = Arc::new(service);
    let url = "https://dev.azure.com/org/proj/_git/app/pullrequest/9";
    let elsewhere = json!([{"path": "other", "side": "new", "line": 1, "body": "x"}]);
    let refused = params(url, "comment", "", elsewhere);
    assert!(submit(service.clone(), caller(), refused).await.is_err());
    assert!(posts!(seen).is_empty());
    let sent = submit(
        service,
        caller(),
        params(url, "request-changes", "Fix", three()),
    )
    .await;
    assert_eq!(sent.unwrap(), json!({"status": "submitted"}));
    let posts = posts!(seen);
    assert_eq!(posts.len(), 4, "three on lines, then the text");
    assert_eq!(
        posts[1].1["threadContext"],
        json!({"filePath": "/a.rs", "leftFileStart": {"line": 7, "offset": 1},
            "leftFileEnd": {"line": 9, "offset": 1}})
    );
    assert_eq!(
        posts[2].1["pullRequestThreadContext"],
        json!({"changeTrackingId": 2, "iterationContext":
            {"firstComparingIteration": 2, "secondComparingIteration": 2}})
    );
    assert!(posts[3].1.get("threadContext").is_none());
    assert_eq!(
        seen.lock().unwrap().last().unwrap().method,
        "GET",
        "the head is read again"
    );
}

/// An answer that comes too late tells nobody how many are there.
#[tokio::test]
async fn posting_one_by_one_stops_in_time_to_say_so() {
    let desk = desk(Kind::Gitlab, |_, _| {
        json!({"iid": 3, "sha": HEAD, "id": "d",
            "diff_refs": {"base_sha": "b", "start_sha": "s", "head_sha": HEAD}})
    })
    .await;
    let url = format!("{}/team/app/-/merge_requests/3", desk.site);
    let pr = desk.service.parse(&url, None).unwrap();
    let mut comments: Vec<LineComment> = serde_json::from_value(three()).unwrap();
    check(&mut comments).unwrap();
    let (sent, error) = post(&desk.service, &pr, HEAD, &comments, Instant::now()).await;
    assert_eq!((sent, posts!(desk.seen).len()), (0, 0));
    assert!(!http::uncertain(&error.unwrap()));
}
