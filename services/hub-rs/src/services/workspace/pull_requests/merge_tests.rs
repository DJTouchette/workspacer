//! `pr.merge` and `pr.markReady` against a local stand-in for GitHub.
use super::super::review::tests::caller;
use super::super::tests::{Seen, fake, query_text};
use super::*;
use std::sync::Mutex;

const HEAD: &str = "1111111111111111111111111111111111111111";
const MOVED: &str = "2222222222222222222222222222222222222222";
const GITHUB: &str = "https://github.com/o/r/pull/7";

/// A pull request that is ready to merge, with `more` on it.
fn node(more: Value) -> Value {
    let mut node = json!({"id": "PR_7", "state": "OPEN", "isDraft": false, "headRefOid": HEAD,
        "baseRefName": "main", "mergeStateStatus": "CLEAN", "viewerCanUpdate": true, "viewerCanEnableAutoMerge": false,
        "isMergeQueueEnabled": false, "isInMergeQueue": false, "autoMergeRequest": null});
    for (key, value) in more.as_object().unwrap() {
        node[key] = value.clone();
    }
    node
}

fn repository(node: Value) -> Value {
    json!({"data": {"repository": {"mergeCommitAllowed": true, "squashMergeAllowed": true,
        "rebaseMergeAllowed": false, "autoMergeAllowed": true,
        "viewerDefaultMergeMethod": "MERGE", "viewerPermission": "WRITE", "pullRequest": node}}})
}

fn order(action: &str, id: &str) -> Merge {
    serde_json::from_value(json!({"url": GITHUB, "action": action, "commit": HEAD,
        "target": "main", "requestId": id}))
    .unwrap()
}

fn mutations(seen: &Arc<Mutex<Vec<Seen>>>) -> Vec<(String, Value)> {
    seen.lock()
        .unwrap()
        .iter()
        .filter(|s| query_text(s).starts_with("mutation"))
        .map(|s| (query_text(s).to_owned(), s.body["variables"].clone()))
        .collect()
}

/// A service whose reads find `nodes` in turn (the last one from then on)
/// and whose mutations are answered with `answer`.
async fn github(nodes: Vec<Value>, answer: (u16, Value)) -> (Arc<Service>, Arc<Mutex<Vec<Seen>>>) {
    let reads = Mutex::new(nodes.into_iter().map(node).collect::<Vec<_>>());
    let (service, seen) = fake(Arc::new(move |request| {
        if query_text(request).starts_with("mutation") {
            return answer.clone();
        }
        let mut reads = reads.lock().unwrap();
        let node = if reads.len() > 1 {
            reads.remove(0)
        } else {
            reads[0].clone()
        };
        if query_text(request).contains("node(id:$pr)") {
            return (200, json!({"data": {"node": node}}));
        }
        (200, repository(node))
    }))
    .await;
    (Arc::new(service), seen)
}

fn merged() -> (u16, Value) {
    (
        200,
        json!({"data": {"mergePullRequest": {"pullRequest": {"merged": true}}}}),
    )
}

#[tokio::test]
async fn only_the_server_owner_may_merge_or_end_a_draft() {
    let (service, seen) = github(vec![json!({})], merged()).await;
    let owner = caller();
    for caller in [
        // A session's token, with and without the facade's trust.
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
        Caller {
            authenticated_host: false,
            ..owner.clone()
        },
        Caller {
            scope: "view".into(),
            ..owner.clone()
        },
        Caller {
            federated: true,
            ..owner.clone()
        },
        Caller {
            plugin_id: "someone.plugin".into(),
            ..owner.clone()
        },
    ] {
        let error = merge(service.clone(), caller.clone(), order("now", "a"))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("server owner"), "{error}");
        let ready =
            serde_json::from_value(json!({"url": GITHUB, "commit": HEAD, "requestId": "b"}))
                .unwrap();
        let error = mark_ready(service.clone(), caller, ready)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("server owner"), "{error}");
    }
    assert!(seen.lock().unwrap().is_empty(), "nothing was even read");
}

#[tokio::test]
async fn a_merge_names_the_commit_and_is_sent_once() {
    let (service, seen) = github(vec![json!({})], merged()).await;
    // At the desktop, then on the owner's phone: still one merge.
    let phone = Caller {
        authenticated_host: false,
        decider: Some("iPhone".into()),
        ..caller()
    };
    for caller in [caller(), phone] {
        let result = merge(service.clone(), caller, order("now", "once")).await;
        assert_eq!(result.unwrap(), json!({"status": "merged"}));
    }
    let sent = mutations(&seen);
    assert_eq!(sent.len(), 1, "the same request id is one merge");
    assert!(sent[0].0.contains("mergePullRequest"));
    assert!(sent[0].0.contains("expectedHeadOid:$commit"));
    // The user's usual method, when none was picked.
    assert_eq!(
        sent[0].1,
        json!({"pr": "PR_7", "commit": HEAD, "method": "MERGE"})
    );
    let mut squash = order("now", "squash");
    squash.method = Some(MergeMethod::Squash);
    merge(service.clone(), caller(), squash).await.unwrap();
    assert_eq!(mutations(&seen)[1].1["method"], "SQUASH");
    let mut rebase = order("now", "rebase");
    rebase.method = Some(MergeMethod::Rebase);
    let error = merge(service.clone(), caller(), rebase).await.unwrap_err();
    assert!(error.to_string().contains("does not allow"), "{error}");
    assert_eq!(mutations(&seen).len(), 2);
}

#[tokio::test]
async fn nothing_is_sent_for_another_commit_or_past_the_branch_rules() {
    for (found, status) in [
        (json!({"headRefOid": MOVED}), "moved"),
        (json!({"state": "MERGED"}), "merged"),
        (json!({"state": "CLOSED"}), "blocked"),
        // An administrator could get past this one; not from here.
        (json!({"mergeStateStatus": "BLOCKED"}), "blocked"),
        (json!({"mergeStateStatus": "BEHIND"}), "blocked"),
        (json!({"mergeStateStatus": "DIRTY"}), "blocked"),
        (json!({"mergeStateStatus": "UNKNOWN"}), "blocked"),
        (json!({"mergeStateStatus": "NEW_ONE"}), "blocked"),
        (json!({"isDraft": true}), "blocked"),
        // The branch it was stacked on is gone: same commit, another target.
        (json!({"baseRefName": "release"}), "blocked"),
        (json!({"isMergeQueueEnabled": true}), "blocked"),
        (json!({"mergeStateStatus": "UNSTABLE"}), "blocked"),
    ] {
        let (service, seen) = github(vec![found.clone()], merged()).await;
        let result = merge(service, caller(), order("now", "a")).await.unwrap();
        assert_eq!(result["status"], status, "{found}");
        assert!(mutations(&seen).is_empty(), "{found}");
    }
    // The user saw that checks failed and none of them is required.
    let (service, seen) = github(vec![json!({"mergeStateStatus": "UNSTABLE"})], merged()).await;
    let mut anyway = order("now", "a");
    anyway.over_checks = true;
    let result = merge(service, caller(), anyway).await.unwrap();
    assert_eq!(result["status"], "merged");
    assert_eq!(mutations(&seen).len(), 1);
    let (service, _) = github(vec![json!({})], merged()).await;
    let mut short = order("now", "c");
    short.commit = "1111111".into();
    merge(service, caller(), short).await.unwrap_err();
}

#[tokio::test]
async fn a_merge_needs_the_target_the_user_saw() {
    let waiting = json!({"baseRefName": "release", "mergeStateStatus": "BLOCKED",
        "viewerCanEnableAutoMerge": true});
    let (service, seen) = github(vec![waiting], merged()).await;
    let result = merge(service.clone(), caller(), order("when-ready", "a")).await;
    let message = result.unwrap()["message"].to_string();
    assert!(message.contains("release now, not into main"), "{message}");
    for action in ["now", "when-ready"] {
        let mut unsaid = order(action, action);
        unsaid.target = None;
        merge(service.clone(), caller(), unsaid).await.unwrap_err();
    }
    assert!(mutations(&seen).is_empty());
}

#[tokio::test]
async fn only_ways_the_target_branch_takes_are_offered() {
    let linear = json!({"refUpdateRule": {"requiresLinearHistory": true}, "rules": {"nodes": []}});
    let ruled = json!({"refUpdateRule": null, "rules": {"nodes": [
        {"type": "REQUIRED_LINEAR_HISTORY", "parameters": null}]}});
    let squash = json!({"rules": {"nodes": [{"type": "PULL_REQUEST",
        "parameters": {"allowedMergeMethods": ["SQUASH", "REBASE"]}}]}});
    let merge_only = json!({"rules": {"nodes": [{"type": "PULL_REQUEST",
        "parameters": {"allowedMergeMethods": ["MERGE"]}}, {"type": "DELETION", "parameters": {}}]}});
    for (base, methods) in [
        (Value::Null, json!(["merge", "squash"])),
        (linear, json!(["squash"])),
        (ruled, json!(["squash"])),
        (squash, json!(["squash"])),
        (merge_only, json!(["merge"])),
    ] {
        let (service, _) = github(vec![json!({"baseRef": base})], merged()).await;
        let pr = service.parse(GITHUB, None).unwrap();
        let options = service.merge_options(&pr).await.unwrap().unwrap();
        assert_eq!(json!(options.methods), methods, "{base}");
    }
}

#[tokio::test]
async fn github_is_asked_again_while_it_works_it_out() {
    let working = || json!({"mergeStateStatus": "UNKNOWN"});
    let (service, seen) = github(vec![working(), json!({})], merged()).await;
    let result = merge(service, caller(), order("now", "a")).await.unwrap();
    assert_eq!(result["status"], "merged");
    assert_eq!(mutations(&seen).len(), 1);
}

#[tokio::test]
async fn a_lost_answer_is_read_up_on_and_never_sent_again() {
    let lost = || (502, json!("bad gateway"));
    let refused = || {
        (
            200,
            json!({"data": {"mergePullRequest": null}, "errors": [{"type": "UNPROCESSABLE",
                "message": "Head branch was modified. Review and try the merge again."}]}),
        )
    };
    for (answer, after, status) in [
        (lost(), json!({"state": "MERGED"}), Some("merged")),
        (lost(), json!({}), Some("uncertain")),
        (
            (200, json!({"data": {"mergePullRequest": null}})),
            json!({}),
            Some("uncertain"),
        ),
        (refused(), json!({"headRefOid": MOVED}), Some("moved")),
        (refused(), json!({}), None),
    ] {
        let (service, seen) = github(vec![json!({}), after.clone()], answer).await;
        let result = merge(service, caller(), order("now", "a")).await;
        match status {
            Some(status) => assert_eq!(result.unwrap()["status"], status, "{after}"),
            None => assert!(result.unwrap_err().to_string().contains("was modified")),
        }
        assert_eq!(mutations(&seen).len(), 1);
    }
}

#[tokio::test]
async fn a_merge_is_left_to_github_and_taken_back() {
    let waiting = json!({"mergeStateStatus": "BLOCKED", "viewerCanEnableAutoMerge": true});
    let set = json!({"data": {"enablePullRequestAutoMerge": {"pullRequest":
        {"autoMergeRequest": {"enabledAt": "2026-12-01T10:00:00Z"}}}}});
    let (service, seen) = github(vec![waiting], (200, set.clone())).await;
    let result = merge(service, caller(), order("when-ready", "a")).await;
    assert_eq!(result.unwrap(), json!({"status": "scheduled"}));
    let sent = mutations(&seen);
    assert!(sent[0].0.contains("enablePullRequestAutoMerge"));
    assert_eq!(sent[0].1["commit"], HEAD);

    // Not offered by GitHub: not asked for.
    let (service, seen) = github(vec![json!({})], (200, set)).await;
    let result = merge(service, caller(), order("when-ready", "a")).await;
    assert_eq!(result.unwrap()["status"], "blocked");
    assert!(mutations(&seen).is_empty());

    // Whatever is at the head by now.
    let scheduled = json!({"headRefOid": MOVED, "mergeStateStatus": "BLOCKED",
        "autoMergeRequest": {"mergeMethod": "SQUASH", "enabledBy": {"login": "me"}}});
    let off = json!({"data": {"disablePullRequestAutoMerge": {"pullRequest": {"id": "PR_7"}}}});
    let (service, seen) = github(vec![scheduled], (200, off)).await;
    let result = merge(service, caller(), order("cancel", "a")).await;
    assert_eq!(result.unwrap(), json!({"status": "cancelled"}));
    let sent = mutations(&seen);
    assert_eq!(sent.len(), 1);
    assert!(sent[0].0.contains("disablePullRequestAutoMerge"));

    let queued = json!({"isMergeQueueEnabled": true, "isInMergeQueue": true});
    let out = json!({"data": {"dequeuePullRequest": {"mergeQueueEntry": {"id": "E"}}}});
    let (service, seen) = github(vec![queued], (200, out)).await;
    let result = merge(service, caller(), order("cancel", "a")).await;
    assert_eq!(result.unwrap(), json!({"status": "cancelled"}));
    assert!(mutations(&seen)[0].0.contains("dequeuePullRequest"));
}

#[tokio::test]
async fn a_draft_becomes_ready_for_the_commit_that_was_seen() {
    let ready = |id: &str| -> MarkReady {
        serde_json::from_value(json!({"url": GITHUB, "commit": HEAD, "requestId": id})).unwrap()
    };
    let answer = json!({"data": {"markPullRequestReadyForReview":
        {"pullRequest": {"isDraft": false}}}});
    for (found, status, sent) in [
        (json!({"isDraft": true}), Some("ready"), 1),
        (json!({}), Some("ready"), 0),
        (
            json!({"isDraft": true, "headRefOid": MOVED}),
            Some("moved"),
            0,
        ),
        (json!({"isDraft": true, "viewerCanUpdate": false}), None, 0),
    ] {
        let (service, seen) = github(vec![found.clone()], (200, answer.clone())).await;
        let result = mark_ready(service, caller(), ready("a")).await;
        match status {
            Some(status) => assert_eq!(result.unwrap()["status"], status, "{found}"),
            None => assert!(result.is_err()),
        }
        assert_eq!(mutations(&seen).len(), sent, "{found}");
    }
}

#[tokio::test]
async fn two_changes_of_one_pull_request_are_not_sent_at_once() {
    let (service, seen) = github(vec![json!({})], merged()).await;
    service.merges.begin(GITHUB);
    let error = merge(service, caller(), order("now", "a"))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("already being"), "{error}");
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn pr_get_says_what_can_be_done() {
    let (service, _) = fake(Arc::new(|request| {
        if query_text(request).contains("mergeStateStatus") {
            return (
                200,
                repository(node(json!({"mergeStateStatus": "UNSTABLE"}))),
            );
        }
        (
            200,
            json!({"data": {"repository": {"pullRequest": {"id": "PR_7", "number": 7,
            "title": "T", "url": GITHUB, "state": "OPEN", "headRefOid": HEAD}}}}),
        )
    }))
    .await;
    let get = |service: Arc<Service>| {
        service.get(serde_json::from_value(json!({"url": GITHUB})).unwrap())
    };
    let found = get(Arc::new(service)).await.unwrap();
    assert_eq!(found["title"], "T");
    let merge = &found["merge"];
    assert_eq!(merge["methods"], json!(["merge", "squash"]));
    assert_eq!(
        (&merge["state"], &merge["canSchedule"]),
        (&json!("checks"), &json!(false))
    );
    assert!(
        merge["scheduleProblem"]
            .as_str()
            .unwrap()
            .contains("requires")
    );
    assert!(merge.get("id").is_none() && merge.get("scheduled").is_none());

    // A server without rulesets is asked again without them.
    let (service, _) = fake(Arc::new(|request| {
        if query_text(request).contains("rules(") {
            return (
                200,
                json!({"errors": [{"message": "Field 'rules' doesn't exist"}]}),
            );
        }
        assert!(query_text(request).contains("requiresLinearHistory"));
        let linear = json!({"refUpdateRule": {"requiresLinearHistory": true}});
        (200, repository(node(json!({"baseRef": linear}))))
    }))
    .await;
    let pr = service.parse(GITHUB, None).unwrap();
    let options = service.merge_options(&pr).await.unwrap().unwrap();
    assert_eq!(options.state, MergeState::Ready);
    assert_eq!(options.methods, [MergeMethod::Squash]);

    // An older server does not know the fields: the rest is still there.
    let (service, _) = fake(Arc::new(|request| {
        if query_text(request).contains("mergeStateStatus") {
            return (
                200,
                json!({"errors": [{"message": "Field 'mergeStateStatus' doesn't exist"}]}),
            );
        }
        (
            200,
            json!({"data": {"repository": {"pullRequest": {"id": "PR_7", "number": 7,
            "title": "T", "url": GITHUB, "state": "OPEN", "headRefOid": HEAD}}}}),
        )
    }))
    .await;
    let found = get(Arc::new(service)).await.unwrap();
    assert_eq!(found["title"], "T");
    assert!(
        found["merge"]["problem"]
            .as_str()
            .unwrap()
            .contains("exist")
    );
}
