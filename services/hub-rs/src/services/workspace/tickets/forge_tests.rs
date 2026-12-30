//! Issues of GitLab and Gitea as tickets: against stand-ins that answer as
//! GitLab 19.7 and Gitea 28.5 were seen to, and (ignored) against the real
//! servers `pull_requests/live_tests.rs` describes.
use super::{
    Service,
    forms::FieldAnswer,
    proposals::Proposals,
    tests::{Reply, Seen, decoded, rest},
    tracker::TrackerId,
    write::{Decider, Outcome, Write},
};
use crate::services::{
    shell::config::Config,
    workspace::pull_requests::{
        credentials::{Auth, Credentials},
        live_tests::{Live, unique},
        remote::Kind,
        review::tests::caller,
    },
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

pub(super) struct Desk {
    pub service: Arc<Service>,
    pub seen: Arc<Mutex<Vec<Seen>>>,
    pub site: String,
    pub dir: tempfile::TempDir,
}

/// A hub whose `on` is the stand-in `reply` answers for.
pub(super) async fn desk(on: TrackerId, extra: Value, reply: Reply) -> Desk {
    let (_, seen, site) = rest(super::jira::Api::Server, &[], reply).await;
    desk_at(on, extra, seen, site)
}

fn desk_at(on: TrackerId, extra: Value, seen: Arc<Mutex<Vec<Seen>>>, site: String) -> Desk {
    let dir = tempfile::tempdir().unwrap();
    let token = dir.path().join("token");
    std::fs::write(&token, "secret\n").unwrap();
    let projects = json!(["Team/app", "team/lib"]);
    let mut config = match on {
        TrackerId::Github => json!({"tickets": {"github": {"site": site, "projects": projects}}}),
        _ => json!({
            "gitServers": {on.id(): {"site": site, "tokenFile": token}},
            "tickets": {on.id(): {"projects": projects}},
        }),
    };
    merge(&mut config, extra);
    let path = dir.path().join("config.yaml");
    std::fs::write(&path, config.to_string()).unwrap();
    let service = Service::new(
        Arc::new(Config::open(path)),
        None,
        dir.path(),
        signed_in("gh-secret"),
    );
    Desk {
        service: Arc::new(service),
        seen,
        site,
        dir,
    }
}

fn merge(into: &mut Value, from: Value) {
    match (into, from) {
        (Value::Object(into), Value::Object(from)) => {
            for (key, value) in from {
                merge(into.entry(key).or_insert(Value::Null), value);
            }
        }
        (into, from) => *into = from,
    }
}

fn gitlab_issue(number: u64, state: &str) -> Value {
    json!({"iid": number, "title": format!("Issue {number}"), "state": state,
        "description": "The *plan*", "updated_at": format!("2026-12-28T16:08:{number:02}.314Z"),
        "assignees": [{"username": "dj"}], "author": {"username": "rev"}, "labels": ["bug"]})
}

/// GitLab with issues 1 (open) and 2 (closed) in `team/app`.
fn gitlab(answer: impl Fn(&Seen) -> Option<(u16, Value)> + Send + Sync + 'static) -> Reply {
    Arc::new(move |seen| {
        if let Some(answer) = answer(seen) {
            return answer;
        }
        let app = "/api/v4/projects/Team%2Fapp";
        let path = seen.path.as_str();
        match (seen.method.as_str(), path.strip_prefix(app)) {
            ("GET", None) if path == "/api/v4/user" => (200, json!({"id": 7, "username": "dj"})),
            ("GET", None) if path == "/api/v4/projects/team%2Flib/issues" => (200, json!([])),
            ("GET", Some("")) => (200, json!({"id": 1})),
            ("GET", Some("/issues")) => (
                200,
                json!([gitlab_issue(2, "closed"), gitlab_issue(1, "opened")]),
            ),
            ("GET", Some("/issues/1")) => (200, gitlab_issue(1, "opened")),
            ("GET", Some("/issues/2")) => (200, gitlab_issue(2, "closed")),
            ("GET", Some("/issues/1/notes")) => (
                200,
                json!([
                {"id": 9, "body": "Second", "author": {"username": "rev"}, "created_at": "2026-12-28T16:00:02Z"},
                {"id": 8, "body": "First", "author": {"username": "dj"}, "created_at": "2026-12-28T16:00:01Z"}]),
            ),
            ("POST", Some("/issues/1/notes")) => (201, json!({"id": 30})),
            ("PUT", Some("/issues/1")) => (200, gitlab_issue(1, "closed")),
            ("POST", Some("/issues")) => (201, gitlab_issue(12, "opened")),
            _ => (404, json!({"message": "404 Not found"})),
        }
    })
}

/// GitHub's sign-in, which the other trackers never use.
pub(crate) fn signed_in(token: &str) -> Arc<Credentials> {
    let auth = Auth::Bearer(token.into());
    Arc::new(Credentials::fixed([(Kind::Github, auth)].into()))
}

pub(super) fn comment(key: &str, body: &str) -> Write {
    Write::Comment {
        key: key.into(),
        body: body.into(),
    }
}

pub(super) fn sent(desk: &Desk) -> Vec<Seen> {
    let mut seen = desk.seen.lock().unwrap();
    std::mem::take(&mut *seen)
        .into_iter()
        .filter(|s| s.method != "GET")
        .collect()
}

#[tokio::test]
async fn gitlab_issues_are_listed_found_and_read() {
    let desk = desk(TrackerId::Gitlab, json!({}), gitlab(|_| None)).await;
    let mine = desk.service.mine(50).await.unwrap();
    assert_eq!(mine.problem, None);
    let ticket = &mine.tickets[0];
    // Spelled as the user listed it, whatever GitLab says.
    assert_eq!(
        (ticket.key.as_str(), ticket.status.as_str()),
        ("Team/app#2", "Closed")
    );
    assert_eq!(ticket.url, format!("{}/Team/app/-/issues/2", desk.site));
    {
        let asked = desk.seen.lock().unwrap();
        let list = asked
            .iter()
            .find(|s| s.path.ends_with("app/issues"))
            .unwrap();
        assert_eq!(decoded(&list.query, "assignee_username"), "dj");
        assert_eq!(list.auth, "Bearer secret");
    }

    let found = desk.service.search("1", 50).await.unwrap();
    let keys: Vec<_> = found.tickets.iter().map(|t| t.key.as_str()).collect();
    assert_eq!(keys, ["Team/app#1"], "not 2, and team/lib has none");
    for key in ["team/APP#1", "#team/app#1"] {
        assert_eq!(
            desk.service.search(key, 50).await.unwrap().tickets[0].key,
            "Team/app#1"
        );
    }
    let read = desk.service.get("team/app#1").await.unwrap();
    assert_eq!(read.description, "The *plan*");
    assert_eq!((read.reporter.as_str(), read.labels.len()), ("rev", 1));
    let said: Vec<_> = read.comments.iter().map(|c| c.body.as_str()).collect();
    assert_eq!(said, ["First", "Second"], "oldest first");
    let missing = desk.service.get("team/app#99").await.unwrap_err();
    assert!(
        missing.to_string().contains("GitLab has no ticket"),
        "{missing}"
    );
}

#[tokio::test]
async fn a_repository_nobody_listed_is_refused_and_asked_nothing() {
    let desk = desk(TrackerId::Gitlab, json!({}), gitlab(|_| None)).await;
    let key = "other/app#1";
    for error in [
        desk.service.get(key).await.unwrap_err(),
        desk.service
            .apply("request-1", comment(key, "hi"))
            .await
            .unwrap_err(),
        desk.service
            .create_fields("other/app", "Issue")
            .await
            .unwrap_err(),
        desk.service.get("team/app/../../x#1").await.unwrap_err(),
    ] {
        assert!(error.to_string().contains("/"), "{error}");
    }
    assert!(desk.seen.lock().unwrap().is_empty());
    let error = desk.service.get("team/app").await.unwrap_err();
    assert!(error.to_string().contains("owner/repo#12"), "{error}");
}

#[tokio::test]
async fn gitlab_changes_are_sent_once_as_text() {
    let desk = desk(TrackerId::Gitlab, json!({}), gitlab(|_| None)).await;
    let write = comment("team/app#1", "Fine\n/close\n  /assign me");
    let done = desk
        .service
        .apply("request-1", write.clone())
        .await
        .unwrap();
    let url = format!("{}/Team/app/-/issues/1", desk.site);
    assert_eq!(
        done,
        Outcome::Done {
            key: "Team/app#1".into(),
            url: url.clone(),
            comment_id: Some("30".into()),
            status: None,
        }
    );
    let again = desk.service.apply("request-1", write).await.unwrap();
    assert_eq!(done, again);
    let posts = sent(&desk);
    assert_eq!(posts.len(), 1, "the same submit is sent once");
    let body = posts[0].body["body"].as_str().unwrap();
    assert!(
        !body.lines().any(|line| line.trim_start().starts_with('/')),
        "{body}"
    );
    assert!(
        desk.service
            .ledger
            .ours(&url, super::ledger::Change::Comment("30"))
    );

    let close = |id: &str| Write::Transition {
        key: "team/app#1".into(),
        transition_id: id.into(),
        fields: Default::default(),
    };
    let done = desk.service.apply("request-2", close("1")).await.unwrap();
    assert!(matches!(done, Outcome::Done { status: Some(s), .. } if s == "Closed"));
    let put = &sent(&desk)[0];
    assert_eq!(
        (put.method.as_str(), &put.body),
        ("PUT", &json!({"state_event": "close"}))
    );
    // It is open: there is nothing to reopen.
    let refused = desk.service.apply("request-3", close("2")).await.unwrap();
    assert!(matches!(refused, Outcome::Rejected { message } if message.contains("sent to GitLab")));

    let create = Write::Create {
        project: "team/app".into(),
        issue_type: "issue".into(),
        title: "New".into(),
        description: "/label ~bug".into(),
        parent: None,
        fields: [("assignee".to_owned(), FieldAnswer::Text("me".into()))].into(),
    };
    let done = desk.service.apply("request-4", create).await.unwrap();
    assert!(matches!(done, Outcome::Done { key, .. } if key == "Team/app#12"));
    let posts = sent(&desk);
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0].body["assignee_ids"], json!([7]));
    assert!(
        !posts[0].body["description"]
            .as_str()
            .unwrap()
            .starts_with('/')
    );
}

/// Only a ticket on the configured site, in a listed repository, is read for
/// news, and only by its own tracker's watch.
#[tokio::test]
async fn an_attached_issue_is_watched_on_its_own_site_only() {
    use crate::services::sessions::session_references::{Draft, Source, admit};
    let desk = desk(TrackerId::Gitlab, json!({}), gitlab(|_| None)).await;
    let site = desk.service.site(TrackerId::Gitlab);
    assert_eq!(site.as_deref(), Some(desk.site.as_str()));
    let watched = |on: TrackerId, url: &str| {
        let draft = Draft {
            url: Some(url.into()),
            ..Default::default()
        };
        let key = admit(draft, Source::User, 1).unwrap().watched_key()?;
        desk.service.watched(on, site.as_deref(), &key, Some(url))
    };
    // As GitLab links it, and as Workspacer does.
    for page in ["work_items", "issues"] {
        let url = format!("{}/team/app/-/{page}/1", desk.site);
        let key = watched(TrackerId::Gitlab, &url);
        assert_eq!(key.as_deref(), Some("Team/app#1"), "{url}");
        assert_eq!(watched(TrackerId::Gitea, &url), None);
        assert_eq!(watched(TrackerId::Jira, &url), None);
    }
    for url in [
        "https://elsewhere.test/team/app/-/issues/1".to_owned(),
        "https://github.com/team/app/issues/1".to_owned(),
        format!("{}/other/app/-/issues/1", desk.site),
    ] {
        assert_eq!(watched(TrackerId::Gitlab, &url), None, "{url}");
    }
}

#[tokio::test]
async fn an_answer_that_is_lost_is_uncertain_and_names_the_tracker() {
    let desk = desk(
        TrackerId::Gitlab,
        json!({}),
        gitlab(|seen| (seen.method == "POST").then(|| (502, json!("gone")))),
    )
    .await;
    let outcome = desk
        .service
        .apply("request-1", comment("team/app#1", "hi"))
        .await
        .unwrap();
    let Outcome::Uncertain { message, .. } = outcome else {
        panic!("{outcome:?}");
    };
    assert!(
        message.contains("Check GitLab before trying again"),
        "{message}"
    );
    assert!(!message.contains("Jira"), "{message}");
}

#[tokio::test]
async fn an_agent_proposes_and_the_user_approves() {
    let desk = desk(TrackerId::Gitlab, json!({}), gitlab(|_| None)).await;
    let file = desk.dir.path().join("ticket-proposals.json");
    let open = || {
        Proposals::open(
            desk.service.clone(),
            Arc::new(|_| None),
            Box::new(|_| {}),
            Some(file.clone()),
        )
    };
    let proposals = open();
    let call =
        json!({"change": "move", "key": "team/app#1", "status": "closed", "reason": "Fixed"});
    let made = proposals.propose_call("a", call).await.unwrap();
    let note = made["note"].as_str().unwrap();
    assert!(note.contains("Nothing has changed in GitLab"), "{note}");
    assert_eq!(made["change"], "move Team/app#1 to Closed");
    assert!(sent(&desk).is_empty());
    let all = open().all();
    let row = &all["proposals"][0];
    assert_eq!(row["shown"]["tracker"], "GitLab", "it is stored: {row}");
    let (id, revision) = (
        row["id"].as_str().unwrap(),
        row["revision"].as_str().unwrap(),
    );
    let done = proposals
        .approve(id, revision, Decider::Computer)
        .await
        .unwrap();
    assert_eq!(done["state"], "applied", "{done}");
    assert_eq!(sent(&desk).len(), 1);
}

#[tokio::test]
async fn trackers_are_listed_beside_each_other_and_one_that_fails_does_not_hide_the_rest() {
    // Jira is set up too, at an address that answers nothing.
    let extra = json!({"tickets": {
        "jira": {"site": "http://127.0.0.1:9", "tokenFile": "/nowhere/token"},
        "gitea": {"projects": ["team/app", "a/b/c"]},
    }});
    let desk = desk(TrackerId::Gitlab, extra, gitlab(|_| None)).await;
    let listed = desk.service.providers(&caller()).await;
    let ids: Vec<_> = listed
        .as_array()
        .unwrap()
        .iter()
        .map(|p| &p["id"])
        .collect();
    assert_eq!(ids, ["jira", "gitlab"]);
    assert_eq!(listed[0]["signedIn"], false);
    let gitlab = &listed[1];
    assert_eq!(
        (&gitlab["signedIn"], &gitlab["user"]),
        (&json!(true), &json!("dj"))
    );
    assert_eq!(
        (&gitlab["canWrite"], &gitlab["problems"]),
        (&json!(true), &json!([]))
    );
    let mine = desk.service.mine(1).await.unwrap();
    assert_eq!((mine.tickets.len(), mine.truncated), (1, true));
    assert!(mine.problem.unwrap().contains("tickets.jira.tokenFile"));
    // Jira's keys still go to Jira.
    let error = desk.service.get("PROJ-1").await.unwrap_err();
    assert!(
        error.to_string().contains("tickets.jira.tokenFile"),
        "{error}"
    );
}

#[tokio::test]
async fn gitea_leaves_pull_requests_out_and_changes_with_its_own_calls() {
    let issue = |number: u64, title: &str| {
        json!({"number": number, "title": title, "state": "open", "body": "b",
            "updated_at": "2026-12-28T16:08:50Z", "user": {"login": "rev"}, "assignees": null,
            "labels": [{"name": "bug"}], "pull_request": null})
    };
    let reply: Reply = Arc::new(move |seen| {
        let path = seen.path.strip_prefix("/api/v1").unwrap();
        let mut pull = issue(3, "Fail over");
        pull["pull_request"] = json!({"merged": false});
        match (seen.method.as_str(), path) {
            ("GET", "/user") => (200, json!({"id": 1, "login": "dj"})),
            ("GET", "/repos/team/lib/issues") => (200, json!([])),
            // It looks for whole words only.
            ("GET", _) if seen.query.contains("q=") => (200, json!([])),
            ("GET", "/repos/Team/app/issues") => (
                200,
                json!([issue(1, "Login fails"), issue(2, "Slow"), pull]),
            ),
            ("GET", "/repos/Team/app/issues/1") => (200, issue(1, "Login fails")),
            ("GET", "/repos/Team/app/issues/3") => (200, pull),
            ("PATCH", "/repos/Team/app/issues/1") => (201, issue(1, "Login fails")),
            ("POST", "/repos/Team/app/issues/1/comments") => (201, json!({"id": 5})),
            _ => (404, json!({"message": "not found"})),
        }
    });
    let desk = desk(TrackerId::Gitea, json!({}), reply).await;
    let found = desk.service.search("fail", 50).await.unwrap();
    let keys: Vec<_> = found.tickets.iter().map(|t| t.key.as_str()).collect();
    assert_eq!(keys, ["Team/app#1"]);
    assert_eq!(
        found.tickets[0].url,
        format!("{}/Team/app/issues/1", desk.site)
    );
    assert!(
        desk.service.get("team/app#3").await.is_err(),
        "a pull request is no ticket"
    );
    // Gitea runs no commands: the text goes as it is.
    desk.service
        .apply("request-1", comment("team/app#1", "/close"))
        .await
        .unwrap();
    let close = Write::Transition {
        key: "team/app#1".into(),
        transition_id: "1".into(),
        fields: Default::default(),
    };
    desk.service.apply("request-2", close).await.unwrap();
    let writes = sent(&desk);
    assert_eq!(writes[0].body, json!({"body": "/close"}));
    assert_eq!(
        (writes[1].method.as_str(), &writes[1].body),
        ("PATCH", &json!({"state": "closed"}))
    );
}

/// Settings' test button.
#[tokio::test]
async fn git_servers_are_tested_with_their_repositories_for_the_owner_only() {
    // Gitea has nothing but a site: it is for pull requests, and shown.
    let extra = json!({"gitServers": {"gitea": {"site": "http://127.0.0.1:9", "tokenFile": "/nowhere/token"}},
        "tickets": {"gitlab": {"projects": ["Team/app", "team/gone"]}}});
    let desk = desk(TrackerId::Gitlab, extra, gitlab(|_| None)).await;
    let tested = desk.service.git_servers(&caller()).await.unwrap();
    assert_eq!(
        (&tested[0]["id"], &tested[0]["user"]),
        (&json!("gitlab"), &json!("dj"))
    );
    assert_eq!(
        tested[0]["problems"],
        json!(["GitLab has no repository team/gone, or you cannot see it"])
    );
    assert_eq!(tested[1]["id"], "gitea");
    assert_eq!(tested[1]["signedIn"], false);
    let error = tested[1]["error"].as_str().unwrap();
    assert!(error.contains("/nowhere/token"), "{error}");

    // The Tickets page lists it only once its issues are tickets.
    let listed = desk.service.providers(&caller()).await;
    assert!(
        listed
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["id"] != "gitea"),
        "{listed}"
    );
    desk.seen.lock().unwrap().clear();
    for stranger in [
        crate::runtime::Caller {
            authenticated_host: false,
            ..caller()
        },
        crate::runtime::Caller {
            federated: true,
            ..caller()
        },
    ] {
        assert!(desk.service.git_servers(&stranger).await.is_err());
    }
    assert!(desk.seen.lock().unwrap().is_empty());
}

#[tokio::test]
#[ignore = "needs a real server: see pull_requests/live_tests.rs"]
async fn live_gitlab_tickets() {
    tickets(Live::new(Kind::Gitlab), "GitLab").await;
}

#[tokio::test]
#[ignore = "needs a real server: see pull_requests/live_tests.rs"]
async fn live_gitea_tickets() {
    tickets(Live::new(Kind::Gitea), "Gitea").await;
}

async fn tickets(live: Live, label: &str) {
    let service = Arc::new(Service::new(
        live.config("dj"),
        None,
        live.dir(),
        signed_in(""),
    ));
    let listed = service.providers(&caller()).await;
    let entry = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["label"] == label)
        .unwrap();
    assert_eq!(
        (&entry["signedIn"], &entry["user"]),
        (&json!(true), &json!("dj")),
        "{entry}"
    );
    let projects = service.projects("").await.unwrap();
    assert_eq!(projects["projects"][0]["key"], live.project.as_str());
    let form = service.create_fields(&live.project, "Issue").await.unwrap();
    assert_eq!(form["fields"][0]["id"], "assignee");
    let gone = service
        .create_fields(&live.project, "Epic")
        .await
        .unwrap_err();
    assert!(gone.to_string().contains("it has Issue"), "{gone}");

    // Created, assigned, its commands as text.
    let word = unique();
    let create = Write::Create {
        project: live.project.to_uppercase(),
        issue_type: "Issue".into(),
        title: format!("Fails on {word}ing"),
        description: "It **fails**.\n/close\n/title pwned".into(),
        parent: None,
        fields: [("assignee".to_owned(), FieldAnswer::Text("me".into()))].into(),
    };
    let request = unique();
    let made = service.apply(&request, create.clone()).await.unwrap();
    let Outcome::Done { key, url, .. } = made.clone() else {
        panic!("{made:?}");
    };
    assert_eq!(
        service.apply(&request, create).await.unwrap(),
        made,
        "sent once"
    );
    assert!(key.starts_with(&live.project), "{key}");
    let ticket = service.get(&key).await.unwrap();
    assert_eq!(ticket.summary.url, url);
    assert_eq!(
        (ticket.summary.assignee.as_str(), ticket.reporter.as_str()),
        ("dj", "dj")
    );
    assert_eq!(ticket.summary.status, "Open");
    assert!(ticket.summary.title.contains(&word));
    assert!(ticket.description.contains("**fails**") && ticket.description.contains("title pwned"));

    // Listed as mine; found by key, number and part of a word.
    let mine = service.mine(50).await.unwrap();
    assert!(mine.tickets.iter().any(|t| t.key == key), "{mine:?}");
    let number = key.rsplit('#').next().unwrap();
    for query in [key.as_str(), number, &format!("#{number}"), &word, ""] {
        let found = service.search(query, 50).await.unwrap();
        assert!(
            found.tickets.iter().any(|t| t.key == key),
            "{query:?}: {found:?}"
        );
    }

    // Commented on, closed and reopened, by an agent's proposal too.
    let said = service
        .apply(&unique(), comment(&key, "Done\n/close"))
        .await
        .unwrap();
    let Outcome::Done {
        comment_id: Some(id),
        ..
    } = said
    else {
        panic!("{said:?}");
    };
    let ticket = service.get(&key).await.unwrap();
    assert_eq!(ticket.comments.last().unwrap().id, id);
    assert_eq!(ticket.comments.last().unwrap().author, "dj");
    assert_eq!(ticket.summary.status, "Open", "the comment ran nothing");
    let proposals = Proposals::open(
        service.clone(),
        Arc::new(|_| None),
        Box::new(|_| {}),
        Some(live.dir().join("ticket-proposals.json")),
    );
    for (status, category) in [("Closed", "done"), ("open", "todo")] {
        let call = json!({"change": "move", "key": key, "status": status, "reason": "Fixed"});
        proposals.propose_call("a", call).await.unwrap();
        let row = proposals.all()["proposals"][0].clone();
        let (id, revision) = (
            row["id"].as_str().unwrap(),
            row["revision"].as_str().unwrap(),
        );
        let done = proposals
            .approve(id, revision, Decider::Computer)
            .await
            .unwrap();
        assert_eq!(done["state"], "applied", "{done}");
        let now = json!(service.get(&key).await.unwrap());
        assert_eq!(now["statusCategory"], category);
    }
    let transitions = service.transitions(&key).await.unwrap();
    assert_eq!(transitions["transitions"][0]["status"], "Closed");

    let missing = service
        .get(&format!("{}#999999", live.project))
        .await
        .unwrap_err();
    assert!(
        missing
            .to_string()
            .contains(&format!("{label} has no ticket")),
        "{missing}"
    );
}
