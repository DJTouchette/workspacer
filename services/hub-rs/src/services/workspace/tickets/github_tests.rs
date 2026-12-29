//! GitHub's issues as tickets, against a stand-in that answers as GitHub's
//! GraphQL and REST APIs are documented to.
use super::{
    changes,
    forge_tests::{Desk, comment, desk, sent},
    forms::FieldAnswer,
    ledger::Change,
    tests::{Reply, Seen},
    tracker::TrackerId,
    write::{Decider, Outcome, Write},
};
use crate::services::{
    sessions::session_references::{Draft, SessionReferences, Source, admit},
    workspace::{
        pull_requests::{credentials::Auth, remote::Kind, review::tests::caller},
        tickets::proposals::Proposals,
    },
};
use serde_json::{Value, json};
use std::sync::Arc;

fn issue(number: u64, title: &str, state: &str, reason: Value) -> Value {
    json!({"number": number, "title": title, "state": state, "stateReason": reason,
        "updatedAt": format!("2026-12-28T16:08:{number:02}Z"), "createdAt": "2026-12-01T10:00:00Z",
        "body": "The *plan*", "author": {"login": "rev"}, "editor": null,
        "repository": {"nameWithOwner": "Team/app"},
        "assignees": {"nodes": [{"login": "dj"}, {"login": "sam"}]},
        "labels": {"nodes": [{"name": "bug"}]},
        "timelineItems": {"nodes": []},
        "comments": {"pageInfo": {"hasPreviousPage": true}, "nodes": [
            {"url": "https://x/Team/app/issues/1#issuecomment-4100000001", "body": "First",
                "createdAt": "2026-12-28T16:00:01Z", "isMinimized": false, "author": {"login": "dj"}},
            {"url": "https://x/Team/app/issues/1#issuecomment-4100000002", "body": "Buy now",
                "createdAt": "2026-12-28T16:00:02Z", "isMinimized": true, "author": {"login": "spam"}},
            {"url": "https://x/Team/app/issues/1#issuecomment-4100000003", "body": "Second",
                "createdAt": "2026-12-28T16:00:03Z", "isMinimized": false, "author": null}]},
    })
}

fn known() -> Vec<Value> {
    vec![
        issue(1, "Login fails", "OPEN", Value::Null),
        issue(2, "Slow", "CLOSED", json!("NOT_PLANNED")),
        issue(12, "Upload", "CLOSED", json!("COMPLETED")),
    ]
}

/// GitHub with [`known`] in `Team/app`, and `team/lib` as `lib` says: a part
/// of the answer, or an error.
fn github(lib: Result<Value, Value>) -> Reply {
    Arc::new(move |seen| {
        let vars = &seen.body["variables"];
        match (seen.method.as_str(), seen.path.as_str()) {
            ("POST", "/api/graphql") => {}
            ("POST", "/api/v3/repos/Team/app/issues") => return (201, json!({"number": 13})),
            ("POST", "/api/v3/repos/Team/app/issues/1/comments") => {
                return (201, json!({"id": 4_100_000_009u64}));
            }
            ("PATCH", "/api/v3/repos/Team/app/issues/1") => return (200, json!({"number": 1})),
            _ => return (404, json!({"message": "Not Found"})),
        }
        let query = seen.body["query"].as_str().unwrap();
        if query == "{viewer{login}}" {
            return (200, json!({"data": {"viewer": {"login": "dj"}}}));
        }
        let (mut data, mut errors) = (json!({}), Vec::new());
        for n in 0.. {
            if let Some(terms) = vars[format!("q{n}")].as_str() {
                let app = terms.contains("repo:Team/app ") && terms.contains("upload");
                let mut elsewhere = issue(5, "Upload elsewhere", "OPEN", Value::Null);
                elsewhere["repository"]["nameWithOwner"] = json!("evil/app");
                // A pull request is an empty node.
                let nodes = if app {
                    json!([known()[2], {}, elsewhere])
                } else {
                    json!([])
                };
                data[format!("s{n}")] = json!({"pageInfo": {"hasNextPage": false}, "nodes": nodes});
                continue;
            }
            let alias = format!("r{n}");
            let name = vars[format!("n{n}")].as_str();
            let refuse = |kind: &str, path: Value| json!({"type": kind, "path": path, "message": format!("no {kind}")});
            match name {
                None => break,
                Some("lib") => match &lib {
                    Ok(part) => data[&alias] = part.clone(),
                    Err(error) => {
                        data[&alias] = Value::Null;
                        let mut error = error.clone();
                        error["path"] = json!([alias]);
                        errors.push(error);
                    }
                },
                Some(name) if name.eq_ignore_ascii_case("app") => {
                    let wanted = &vars[format!("i{n}")];
                    let found = known().into_iter().find(|i| i["number"] == *wanted);
                    if wanted.is_u64() && found.is_none() {
                        errors.push(refuse("NOT_FOUND", json!([alias, "issue"])));
                    }
                    let mine = query.contains("states:OPEN,assignee:\"dj\"");
                    let rows: Vec<Value> = known()
                        .into_iter()
                        .filter(|i| !mine || i["state"] == "OPEN")
                        .collect();
                    data[&alias] = json!({"nameWithOwner": "Team/app", "issue": found,
                        "hasIssuesEnabled": true, "isArchived": false, "viewerPermission": "WRITE",
                        "issues": {"pageInfo": {"hasNextPage": false}, "nodes": rows}});
                }
                Some(_) => {
                    data[&alias] = Value::Null;
                    errors.push(refuse("NOT_FOUND", json!([alias])));
                }
            }
        }
        (200, json!({"data": data, "errors": errors}))
    })
}

fn empty() -> Result<Value, Value> {
    Ok(
        json!({"nameWithOwner": "team/lib", "issue": null, "hasIssuesEnabled": true,
        "isArchived": false, "viewerPermission": "READ",
        "issues": {"pageInfo": {"hasNextPage": false}, "nodes": []}}),
    )
}

async fn open(reply: Reply) -> Desk {
    desk(TrackerId::Github, json!({}), reply).await
}

/// What was changed: every REST call.
fn changed(desk: &Desk) -> Vec<Seen> {
    let mut sent = sent(desk);
    sent.retain(|seen| seen.path != "/api/graphql");
    sent
}

fn moved(key: &str, id: &str) -> Write {
    Write::Transition {
        key: key.into(),
        transition_id: id.into(),
        fields: Default::default(),
    }
}

fn keys(list: &super::model::List) -> Vec<&str> {
    list.tickets.iter().map(|t| t.key.as_str()).collect()
}

#[tokio::test]
async fn issues_are_listed_found_and_read_with_ghs_sign_in() {
    let desk = open(github(empty())).await;
    let mine = desk.service.mine(50).await.unwrap();
    assert_eq!((keys(&mine), &mine.problem), (vec!["Team/app#1"], &None));
    let row = &mine.tickets[0];
    assert_eq!(row.url, format!("{}/Team/app/issues/1", desk.site));
    assert_eq!(
        (row.status.as_str(), row.assignee.as_str()),
        ("Open", "dj, sam")
    );
    assert!(
        desk.seen
            .lock()
            .unwrap()
            .iter()
            .all(|s| s.auth == "Bearer gh-secret")
    );

    // A number: that one, then what starts with it.
    let found = desk.service.search("#1", 50).await.unwrap();
    assert_eq!(keys(&found), ["Team/app#1", "Team/app#12"]);
    // As it is typed among the recent, and what the search adds: never a
    // pull request or another repository's.
    let found = desk.service.search("upl", 50).await.unwrap();
    assert_eq!(keys(&found), ["Team/app#12"]);
    let found = desk
        .service
        .search("upload repo:evil/app", 50)
        .await
        .unwrap();
    assert_eq!(keys(&found), ["Team/app#12"]);
    let asked = desk
        .seen
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find_map(|s| s.body["variables"]["q0"].as_str().map(str::to_owned));
    assert_eq!(
        asked.as_deref(),
        Some("repo:Team/app is:issue sort:updated-desc in:title upload repo evil app")
    );
    let found = desk.service.search("team/APP#2", 50).await.unwrap();
    assert_eq!(found.tickets[0].status, "Closed as not planned");

    let read = desk.service.get("team/app#1").await.unwrap();
    assert_eq!((read.reporter.as_str(), read.labels.len()), ("rev", 1));
    let said: Vec<_> = read
        .comments
        .iter()
        .map(|c| (c.id.as_str(), c.author.as_str(), c.body.as_str()))
        .collect();
    assert_eq!(
        said,
        [
            ("4100000001", "dj", "First"),
            ("4100000003", "ghost", "Second")
        ]
    );
    assert!(read.comments_truncated);
    // 9999999999 is no number GitHub can be asked for.
    for key in ["team/app#99", "team/app#9999999999", "team/lib#1"] {
        let error = desk.service.get(key).await.unwrap_err().to_string();
        assert!(error.contains("GitHub has no ticket"), "{error}");
    }
}

/// A repository that cannot be read costs its own issues and no others', and
/// is named.
#[tokio::test]
async fn a_repository_that_cannot_be_read_does_not_hide_the_others() {
    let saml = json!({"type": "FORBIDDEN", "message": "Resource protected by organization SAML enforcement"});
    let desk = open(github(Err(saml))).await;
    for list in [
        desk.service.mine(50).await.unwrap(),
        desk.service.search("login", 50).await.unwrap(),
    ] {
        assert_eq!(keys(&list), ["Team/app#1"]);
        let problem = list.problem.unwrap();
        assert!(
            problem.contains("team/lib") && problem.contains("SAML"),
            "{problem}"
        );
    }
    let error = desk.service.get("team/lib#1").await.unwrap_err();
    assert!(error.to_string().contains("SAML"), "{error}");
    let tested = desk.service.git_servers(&caller()).await.unwrap();
    assert_eq!(
        (&tested[0]["id"], &tested[0]["user"]),
        (&json!("github"), &json!("dj"))
    );
    let problems = tested[0]["problems"].as_array().unwrap();
    assert!(problems.len() == 1 && problems[0].as_str().unwrap().contains("SAML"));

    // Beside a tracker that does not answer at all: both are named.
    let extra =
        json!({"tickets": {"jira": {"site": "http://127.0.0.1:9", "tokenFile": "/nowhere/token"}}});
    let gone = Err(json!({"type": "NOT_FOUND", "message": "Could not resolve"}));
    let desk = super::forge_tests::desk(TrackerId::Github, extra, github(gone)).await;
    let mine = desk.service.mine(50).await.unwrap();
    assert_eq!(keys(&mine), ["Team/app#1"]);
    let problem = mine.problem.unwrap();
    assert!(
        problem.contains("GitHub has no repository team/lib") && problem.contains("jira"),
        "{problem}"
    );
}

/// GitHub leads from a repository's old name to it, but its search does not.
#[tokio::test]
async fn a_renamed_repository_is_searched_by_its_name_now() {
    let desk = open(Arc::new(|seen| {
        let vars = &seen.body["variables"];
        let mut found = issue(7, "Upload stalls", "OPEN", Value::Null);
        found["repository"]["nameWithOwner"] = json!("team/new");
        let none = json!({"pageInfo": {"hasNextPage": false}, "nodes": []});
        let (mut data, mut errors) = (json!({}), Vec::new());
        for n in 0..2 {
            if let Some(terms) = vars[format!("q{n}")].as_str() {
                let mut part = none.clone();
                if terms.contains("repo:team/new ") {
                    part["nodes"] = json!([found]);
                }
                // Neither the old name nor the other repository can be read.
                if terms.contains("stalls") && !terms.contains("repo:team/new ") {
                    let message = format!("timed out on {n}");
                    errors.push(json!({"path": [format!("s{n}")], "message": message}));
                }
                data[format!("s{n}")] = part;
            } else if let Some(name) = vars[format!("n{n}")].as_str() {
                let now = if name == "lib" {
                    "team/new"
                } else {
                    "Team/app"
                };
                data[format!("r{n}")] = json!({"nameWithOwner": now, "issues": none});
            }
        }
        (200, json!({"data": data, "errors": errors}))
    }))
    .await;
    let found = desk.service.search("upload", 50).await.unwrap();
    assert_eq!(
        (keys(&found), found.problem.clone()),
        (vec!["team/lib#7"], None)
    );
    // What was said of the old name is dropped, of the other one it is kept.
    let found = desk.service.search("stalls", 50).await.unwrap();
    assert_eq!(
        (keys(&found), found.problem.as_deref()),
        (vec!["team/lib#7"], Some("Team/app: timed out on 0"))
    );
}

/// Nothing usable is listed: that is said, and GitHub is not asked nonsense.
#[tokio::test]
async fn a_misspelled_repository_is_the_only_problem_told() {
    let extra = json!({"tickets": {"github": {"projects": ["app"]}}});
    let desk = super::forge_tests::desk(TrackerId::Github, extra, github(empty())).await;
    let tested = desk.service.git_servers(&caller()).await.unwrap();
    let problems = tested[0]["problems"].as_array().unwrap();
    assert_eq!(problems.len(), 1, "{problems:?}");
    let asked = sent(&desk);
    assert!(
        asked
            .iter()
            .all(|s| !s.body.to_string().contains("query(){"))
    );
}

/// Answers `limited` to everything.
fn refusing(status: u16, body: Value) -> Reply {
    Arc::new(move |_| (status, body.clone()))
}

#[tokio::test]
async fn a_failure_is_told_apart_from_a_limit() {
    for error in [
        json!({"type": "RATE_LIMITED", "message": "exceeded"}),
        json!({"type": "RATE_LIMIT", "code": "graphql_rate_limit", "message": "exceeded"}),
        json!({"message": "You have exceeded a secondary rate limit"}),
    ] {
        let desk = open(refusing(200, json!({"errors": [error]}))).await;
        let error = desk.service.mine(50).await.unwrap_err();
        assert_eq!(changes::throttled(&error), Some(None), "{error}");
        let key = "Team/app#1".to_owned();
        let rows = desk.service.rows(TrackerId::Github, &[key]).await;
        assert!(rows.missing.is_empty() && rows.stopped.is_some());
    }
    // How long is in the headers, also when it is refused as if forbidden.
    let resets = chrono::Utc::now().timestamp() + 900;
    let spent = json!({"resetsAt": resets, "message": "API rate limit exceeded",
        "errors": [{"type": "RATE_LIMIT", "message": "exceeded"}]});
    for status in [200, 403] {
        let desk = open(refusing(status, spent.clone())).await;
        let error = desk.service.mine(50).await.unwrap_err();
        let wait = changes::throttled(&error).flatten().unwrap().as_secs();
        assert!((800..=900).contains(&wait), "{wait}");
    }
    // Without those a 403 is about permissions.
    let desk = open(refusing(403, json!({"message": "Forbidden"}))).await;
    let error = desk.service.mine(50).await.unwrap_err();
    assert_eq!(changes::throttled(&error), None, "{error}");

    // The question itself refused: never an empty list, or a missing issue.
    let desk = open(refusing(
        200,
        json!({"data": null, "errors": [{"message": "Something went wrong"}]}),
    ))
    .await;
    let error = desk.service.get("team/app#1").await.unwrap_err();
    assert!(
        error.to_string().contains("Something went wrong"),
        "{error}"
    );

    let desk = open(refusing(401, json!({"message": "Bad credentials"}))).await;
    let error = desk.service.mine(50).await.unwrap_err();
    assert!(error.to_string().contains("gh auth login"), "{error}");
    assert_eq!(desk.seen.lock().unwrap().len(), 2, "signed in again once");

    // A token kept from before is not used again once GitHub refused it.
    let answers = github(empty());
    let desk = open(Arc::new(move |seen| match seen.auth.as_str() {
        "Bearer stale" => (401, json!({"message": "Bad credentials"})),
        _ => answers(seen),
    }))
    .await;
    let host = desk.service.forge(TrackerId::Github).server.unwrap().host;
    let stale = Auth::Bearer("stale".into());
    desk.service.credentials.keep(Kind::Github, &host, stale);
    assert_eq!(keys(&desk.service.mine(50).await.unwrap()), ["Team/app#1"]);
    assert_eq!(desk.seen.lock().unwrap()[0].auth, "Bearer stale");
}

#[tokio::test]
async fn changes_go_to_the_issue_once_with_the_reason_it_is_closed_for() {
    let desk = open(github(empty())).await;
    let done = desk
        .service
        .apply("request-1", comment("team/app#1", "Fine\n/close"))
        .await
        .unwrap();
    let url = format!("{}/Team/app/issues/1", desk.site);
    assert_eq!(
        done,
        Outcome::Done {
            key: "Team/app#1".into(),
            url: url.clone(),
            comment_id: Some("4100000009".into()),
            status: None,
        }
    );
    let posts = changed(&desk);
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0].body, json!({"body": "Fine\n/close"}));
    assert_eq!(posts[0].auth, "Bearer gh-secret");
    assert!(
        desk.service
            .ledger
            .ours(&url, Change::Comment("4100000009"))
    );

    for (request, id, reason, status) in [
        ("request-2", "1", "completed", "Closed"),
        ("request-3", "3", "not_planned", "Closed as not planned"),
    ] {
        let done = desk.service.apply(request, moved("team/app#1", id)).await;
        assert!(
            matches!(done.unwrap(), Outcome::Done { status: Some(s), .. } if s == status),
            "{request}"
        );
        assert_eq!(
            changed(&desk)[0].body,
            json!({"state": "closed", "state_reason": reason})
        );
    }
    // Neither reopening an open one, nor a pull request (which is no issue),
    // nor a repository that is not listed.
    for (request, write) in [
        ("request-4", moved("team/app#1", "2")),
        ("request-5", comment("team/app#3", "hi")),
    ] {
        let refused = desk.service.apply(request, write).await.unwrap();
        assert!(
            matches!(refused, Outcome::Rejected { message } if message.contains("sent to GitHub"))
        );
    }
    let write = comment("other/app#1", "hi");
    assert!(desk.service.apply("request-6", write).await.is_err());
    assert!(changed(&desk).is_empty());
}

#[tokio::test]
async fn an_issue_is_created_and_assigned_only_where_the_user_may() {
    let desk = open(github(empty())).await;
    let create = |project: &str| Write::Create {
        project: project.into(),
        issue_type: "issue".into(),
        title: "New".into(),
        description: "Text".into(),
        parent: None,
        fields: [("assignee".to_owned(), FieldAnswer::Text("me".into()))].into(),
    };
    let done = desk.service.apply("request-1", create("team/app")).await;
    assert!(matches!(done.unwrap(), Outcome::Done { key, .. } if key == "Team/app#13"));
    assert_eq!(
        changed(&desk)[0].body,
        json!({"title": "New", "body": "Text", "assignees": ["dj"]})
    );
    // GitHub would create it and leave the assignee out without a word.
    let refused = desk.service.apply("request-2", create("team/lib")).await;
    assert!(
        matches!(refused.unwrap(), Outcome::Rejected { message } if message.contains("may not assign"))
    );
    let form = desk
        .service
        .create_fields("team/lib", "Issue")
        .await
        .unwrap();
    assert_eq!(form["fields"], json!([]));
    assert!(changed(&desk).is_empty());

    let off = Ok(json!({"nameWithOwner": "team/lib", "hasIssuesEnabled": false, "issues": {}}));
    let desk = open(github(off)).await;
    let error = desk.service.create_fields("team/lib", "Issue").await;
    assert!(error.unwrap_err().to_string().contains("turned off"));
}

/// A transferred issue answers from its new repository, which nobody listed.
#[tokio::test]
async fn an_issue_that_moved_away_is_not_read_or_changed() {
    let mut there = issue(1, "Secret", "OPEN", Value::Null);
    there["repository"]["nameWithOwner"] = json!("other/place");
    let desk = open(github(Ok(
        json!({"nameWithOwner": "team/lib", "issue": there}),
    )))
    .await;
    assert!(desk.service.get("team/lib#1").await.is_err());
    let write = comment("team/lib#1", "hi");
    let refused = desk.service.apply("request-1", write).await.unwrap();
    assert!(matches!(refused, Outcome::Rejected { .. }), "{refused:?}");
    assert!(changed(&desk).is_empty());
}

#[tokio::test]
async fn an_agent_proposes_a_move_by_its_status_and_the_user_approves() {
    let desk = open(github(empty())).await;
    let proposals = Proposals::open(
        desk.service.clone(),
        Arc::new(|_| None),
        Box::new(|_| {}),
        None,
    );
    let call = json!({"change": "move", "key": "team/app#1", "status": "closed as not planned",
        "reason": "Out of scope"});
    let made = proposals.propose_call("a", call).await.unwrap();
    assert_eq!(made["change"], "move Team/app#1 to Closed as not planned");
    assert!(changed(&desk).is_empty());
    let row = proposals.all()["proposals"][0].clone();
    assert_eq!(row["shown"]["tracker"], "GitHub");
    let text = |key: &str| row[key].as_str().unwrap().to_owned();
    let done = proposals
        .approve(&text("id"), &text("revision"), Decider::Computer)
        .await
        .unwrap();
    assert_eq!(done["state"], "applied", "{done}");
    assert_eq!(changed(&desk)[0].body["state_reason"], "not_planned");
}

/// The watch: at a glance, then in full with who did what.
#[tokio::test]
async fn an_attached_issue_is_followed_when_its_repository_is_listed() {
    let desk = open(github(Err(json!({"type": "FORBIDDEN", "message": "SAML"})))).await;
    let asked: Vec<String> = ["Team/app#1", "Team/app#99", "team/lib#1"]
        .map(String::from)
        .into();
    let rows = desk.service.rows(TrackerId::Github, &asked).await;
    assert!(rows.stopped.is_none());
    assert_eq!(rows.found.keys().collect::<Vec<_>>(), ["Team/app#1"]);
    assert_eq!(rows.missing, ["Team/app#99", "team/lib#1"]);
    let detail = desk.service.detail("team/app#1").await.unwrap();
    assert_eq!((detail.comments.len(), detail.older), (2, true));
    assert_eq!(detail.moved, None);

    let store = SessionReferences::default();
    let service = desk.service.clone();
    store.follow(Box::new(move |attached| service.follows(attached)));
    // Six issues of other people's projects take no place from the user's.
    let others = (1..=6).map(|n| format!("https://github.com/other/app/issues/{n}"));
    let ours = format!("{}/Team/app/issues/1", desk.site);
    for url in others.chain([ours.clone(), "https://github.com/Team/app/issues/1".into()]) {
        let draft = Draft {
            key: Some(url.rsplit('/').next().unwrap().to_owned() + &url),
            url: Some(url),
            kind: Some("ticket".into()),
            ..Default::default()
        };
        store
            .attach("s", admit(draft, Source::User, 1).unwrap())
            .unwrap();
    }
    assert_eq!(
        store.notifying("s"),
        [("Team/app#1".to_owned(), Some(ours))]
    );
    let shown = store.shown(&store.get("s"));
    assert_eq!(shown[0].get("updates"), None);
    assert_eq!(shown[6]["updates"], "on");
    assert_eq!(shown[7].get("updates"), None, "on another server");
}

#[tokio::test]
async fn who_closed_it_and_why_is_read_from_its_history() {
    let mut closed = issue(1, "Done", "CLOSED", json!("COMPLETED"));
    closed["editor"] = json!({"login": "sam"});
    closed["timelineItems"] = json!({"nodes": [
        {"__typename": "ReopenedEvent", "actor": {"login": "dj"}},
        {"__typename": "ClosedEvent", "actor": {"login": "rev"}, "stateReason": "COMPLETED"}]});
    closed["repository"]["nameWithOwner"] = json!("team/lib");
    let desk = open(github(Ok(
        json!({"nameWithOwner": "team/lib", "issue": closed}),
    )))
    .await;
    let detail = desk.service.detail("team/lib#1").await.unwrap();
    let moved = detail.moved.unwrap();
    assert_eq!(
        (moved.from.as_str(), moved.to.as_str(), moved.by.as_str()),
        ("Open", "Closed", "rev")
    );
    assert_eq!(moved.to, detail.summary.status);
    assert_eq!(detail.described_by.as_deref(), Some("sam"));
}

#[tokio::test]
async fn a_repository_listed_twice_is_the_first_trackers() {
    let extra = json!({"tickets": {"gitea": {"projects": ["team/lib"]}},
        "gitServers": {"gitea": {"site": "http://127.0.0.1:9", "tokenFile": "/nowhere"}}});
    let desk = desk(TrackerId::Github, extra, github(empty())).await;
    let listed = desk.service.providers(&caller()).await;
    let github = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "github")
        .unwrap();
    assert_eq!(github["projects"], json!(["Team/app"]));
    assert_eq!(github["transport"], "gh");
    let problem = github["problems"][0].as_str().unwrap();
    assert!(problem.contains("tickets.gitea.projects"), "{problem}");
}

#[test]
fn what_is_created_reads_right() {
    use super::write::one;
    assert_eq!(
        (one("Issue"), one("Bug")),
        ("an Issue".into(), "a Bug".into())
    );
}
