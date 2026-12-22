//! Changing Jira, against a local stand-in for its REST API: what is sent,
//! what each answer comes back as, and that nothing is sent twice.
use super::{
    Service,
    forms::{FieldAnswer, Presence},
    jira::{Api, Settings, Transport},
    ledger::Change,
    tests::{Reply, Seen, decoded, issue, rest},
    write::{Outcome, Write},
};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn comment(body: &str) -> Write {
    Write::Comment {
        key: "proj-7".into(),
        body: body.into(),
    }
}

fn create(title: &str) -> Write {
    Write::Create {
        project: "proj".into(),
        issue_type: "bug".into(),
        title: title.into(),
        description: String::new(),
        parent: None,
        fields: Default::default(),
    }
}

fn posts(seen: &Mutex<Vec<Seen>>) -> Vec<Seen> {
    let seen = seen.lock().unwrap();
    seen.iter()
        .filter(|s| s.method == "POST")
        .cloned()
        .collect()
}

fn severity(required: bool) -> Value {
    json!({"fieldId": "customfield_1", "name": "Severity", "required": required,
        "schema": {"type": "option"}, "allowedValues": [{"id": "11", "value": "Major"}]})
}

/// A Jira with one project (Bug and Sub-task), whose Bug asks for `extra`.
fn jira(extra: Vec<Value>) -> Reply {
    Arc::new(move |seen| {
        let path = seen.path.split("/rest/api/").nth(1).unwrap_or_default();
        let path = path.split_once('/').map_or("", |(_, rest)| rest);
        match (seen.method.as_str(), path) {
            ("GET", "issue/createmeta/PROJ/issuetypes") => (
                200,
                json!({"startAt": 0, "total": 2,
                "issueTypes": [{"id": "1", "name": "Bug", "subtask": false},
                    {"id": "5", "name": "Sub-task", "subtask": true}]}),
            ),
            ("GET", path) if path.starts_with("issue/createmeta/PROJ/issuetypes/") => {
                let mut fields = vec![
                    json!({"fieldId": "summary", "name": "Summary", "required": true, "schema": {"type": "string"}}),
                    json!({"fieldId": "project", "name": "Project", "required": true, "schema": {"type": "project"}}),
                    json!({"fieldId": "issuetype", "name": "Type", "required": true, "schema": {"type": "issuetype"}}),
                    json!({"fieldId": "description", "name": "Description", "required": false, "schema": {"type": "string"}}),
                ];
                fields.extend(extra.clone());
                let total = fields.len();
                (200, json!({"startAt": 0, "total": total, "fields": fields}))
            }
            ("GET", "myself") => (200, json!({"accountId": "acc-1", "name": "ada"})),
            ("GET", "issue/PROJ-7/transitions") => (
                200,
                json!({"transitions": [
                    {"id": "21", "name": "Start", "to": {"name": "In Progress", "statusCategory": {"key": "indeterminate"}}, "fields": {}},
                    {"id": "31", "name": "Finish", "to": {"name": "Done", "statusCategory": {"key": "done"}},
                     "fields": {"resolution": {"name": "Resolution", "required": true, "hasDefaultValue": false,
                        "schema": {"type": "resolution", "system": "resolution"},
                        "allowedValues": [{"id": "10000", "name": "Fixed"}]}}},
                    {"id": "41", "name": "Ship", "to": {"name": "Shipped", "statusCategory": {"key": "done"}},
                     "fields": {"customfield_9": {"name": "Release", "required": true, "schema": {"type": "version"}}}},
                    {"id": "51", "name": "Hidden", "isAvailable": false, "to": {"name": "Nope"}}
                ]}),
            ),
            ("POST", "issue/PROJ-7/comment") => (201, json!({"id": "900", "body": "x"})),
            ("POST", "issue/PROJ-7/transitions") => (204, Value::Null),
            ("POST", "issue") => (
                201,
                json!({"id": "10099", "key": "PROJ-99", "self": "https://elsewhere.test/x"}),
            ),
            _ => (
                404,
                json!({"errorMessages": ["Issue does not exist"], "errors": {}}),
            ),
        }
    })
}

#[tokio::test]
async fn a_comment_posts_a_document_and_is_remembered_as_ours() {
    let (service, seen, site) = rest(Api::Cloud, &[], jira(vec![])).await;
    let service = Arc::new(service);
    let outcome = service
        .apply("request-1", comment("Looks **good**\n"))
        .await
        .unwrap();
    let url = format!("{site}/browse/PROJ-7");
    assert_eq!(
        outcome,
        Outcome::Done {
            key: "PROJ-7".into(),
            url: url.clone(),
            comment_id: Some("900".into()),
            status: None,
        }
    );
    let sent = posts(&seen);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].path, "/rest/api/3/issue/PROJ-7/comment");
    assert_eq!(sent[0].auth, "Basic dGVzdA==");
    assert_eq!(
        sent[0].body,
        json!({"body": {"type": "doc", "version": 1, "content": [{"type": "paragraph", "content": [
            {"type": "text", "text": "Looks "},
            {"type": "text", "text": "good", "marks": [{"type": "strong"}]}]}]}})
    );
    assert!(service.ledger.ours(&url, Change::Comment("900")));
    assert!(!service.ledger.ours(&url, Change::Comment("901")));

    // The same submit again answers without sending; the id cannot be used
    // for another change; a new submit of the same text is the user's call.
    let again = service.apply("request-1", comment("Looks **good**")).await;
    assert_eq!(again.unwrap(), outcome);
    assert!(service.apply("request-1", comment("Other")).await.is_err());
    assert_eq!(posts(&seen).len(), 1);
    service
        .apply("request-2", comment("Looks **good**"))
        .await
        .unwrap();
    assert_eq!(posts(&seen).len(), 2);
    // Nothing malformed reaches Jira.
    for (id, write) in [
        ("request-3", comment("  \n")),
        ("request-3", comment(&"x".repeat(40_000))),
        ("short", comment("ok")),
        ("request 3 with spaces", comment("ok")),
        (
            "request-3",
            Write::Comment {
                key: "../x".into(),
                body: "ok".into(),
            },
        ),
        ("request-3", create("two\nlines")),
    ] {
        assert!(service.apply(id, write).await.is_err());
    }
    assert_eq!(posts(&seen).len(), 2);
}

#[tokio::test]
async fn jira_server_gets_wiki_text_on_v2() {
    let (service, seen, _) = rest(Api::Server, &[], jira(vec![])).await;
    let service = Arc::new(service);
    service
        .apply("request-1", comment("# Plan\n\n**now**"))
        .await
        .unwrap();
    let sent = posts(&seen);
    assert_eq!(sent[0].path, "/rest/api/2/issue/PROJ-7/comment");
    assert_eq!(sent[0].body, json!({"body": "h1. Plan\n\n*now*"}));
}

#[tokio::test]
async fn moves_are_checked_against_what_jira_offers_now() {
    let (service, seen, site) = rest(Api::Cloud, &[], jira(vec![])).await;
    let service = Arc::new(service);
    let listed = service.transitions("PROJ-7").await.unwrap();
    let names: Vec<&str> = listed["transitions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["status"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["In Progress", "Done", "Shipped"]);
    assert_eq!(listed["transitions"][0]["statusCategory"], "inProgress");
    assert_eq!(
        decoded(&seen.lock().unwrap()[0].query, "expand"),
        "transitions.fields"
    );
    let to = |id: &str, fields: &[(&str, &str)]| Write::Transition {
        key: "PROJ-7".into(),
        transition_id: id.into(),
        fields: fields
            .iter()
            .map(|(k, v)| ((*k).into(), FieldAnswer::Text((*v).into())))
            .collect(),
    };
    let url = format!("{site}/browse/PROJ-7");
    let before = chrono::Utc::now().timestamp_millis();
    let outcome = service.apply("request-1", to("21", &[])).await.unwrap();
    assert!(
        matches!(&outcome, Outcome::Done { status: Some(s), .. } if s == "In Progress"),
        "{outcome:?}"
    );
    let moved = |name| Change::Status {
        name,
        since: before,
    };
    assert!(service.ledger.ours(&url, moved("In Progress")));
    assert!(!service.ledger.ours(&url, moved("Done")));
    service
        .apply("request-2", to("31", &[("resolution", "10000")]))
        .await
        .unwrap();
    let sent = posts(&seen);
    assert_eq!(sent[0].body, json!({"transition": {"id": "21"}}));
    assert_eq!(
        sent[1].body,
        json!({"transition": {"id": "31"}, "fields": {"resolution": {"id": "10000"}}})
    );

    // A missing answer, one Jira did not offer, a move it no longer offers:
    // nothing is sent.
    for (id, write, why) in [
        ("request-3", to("31", &[]), "Resolution: Jira needs a value"),
        (
            "request-4",
            to("31", &[("resolution", "7")]),
            "not one of Jira's choices",
        ),
        ("request-5", to("51", &[]), "can no longer make that move"),
        ("request-6", to("77", &[]), "can no longer make that move"),
    ] {
        match service.apply(id, write).await.unwrap() {
            Outcome::Rejected { message } => assert!(message.contains(why), "{message}"),
            other => panic!("{other:?}"),
        }
    }
    // A required field without a control says which, and where to go.
    match service.apply("request-7", to("41", &[])).await.unwrap() {
        Outcome::NeedsJira {
            message,
            fields,
            url: page,
        } => {
            assert_eq!(fields, ["Release"]);
            assert_eq!(page, url);
            assert!(message.contains("requires Release to move PROJ-7 to Shipped"));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(posts(&seen).len(), 2);
}

#[tokio::test]
async fn a_ticket_is_created_with_the_fields_its_type_needs() {
    let reporter = json!({"fieldId": "reporter", "name": "Reporter", "required": true,
        "schema": {"type": "user", "system": "reporter"}});
    let (service, seen, site) = rest(Api::Cloud, &[], jira(vec![severity(true), reporter])).await;
    let service = Arc::new(service);
    let form = service.create_fields("proj", "Bug").await.unwrap();
    assert_eq!(form["issueType"]["id"], "1");
    assert_eq!(form["description"], json!(Presence::Optional));
    assert_eq!(form["parent"], "absent");
    assert_eq!(form["fields"][0]["kind"], "select");
    assert_eq!(form["fields"][0]["options"][0]["name"], "Major");

    let mut write = create("Login fails");
    if let Write::Create {
        fields,
        description,
        ..
    } = &mut write
    {
        fields.insert("customfield_1".into(), FieldAnswer::Text("11".into()));
        fields.insert("reporter".into(), FieldAnswer::Text("me".into()));
        *description = "Steps".into();
    }
    let outcome = service.apply("request-1", write).await.unwrap();
    let url = format!("{site}/browse/PROJ-99");
    assert!(
        matches!(&outcome, Outcome::Done { key, url: page, .. } if key == "PROJ-99" && *page == url),
        "the link is the site's, not the one in the answer: {outcome:?}"
    );
    assert!(service.ledger.ours(&url, Change::Created));
    let sent = posts(&seen);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].path, "/rest/api/3/issue");
    let fields = &sent[0].body["fields"];
    assert_eq!(fields["project"], json!({"key": "PROJ"}));
    assert_eq!(fields["issuetype"], json!({"id": "1"}));
    assert_eq!(fields["summary"], "Login fails");
    assert_eq!(fields["customfield_1"], json!({"id": "11"}));
    assert_eq!(fields["reporter"], json!({"id": "acc-1"}));
    assert_eq!(fields["description"]["type"], "doc");

    let subtask = |parent: Option<&str>| Write::Create {
        project: "PROJ".into(),
        issue_type: "5".into(),
        title: "Part".into(),
        description: String::new(),
        parent: parent.map(str::to_owned),
        fields: [
            ("customfield_1".into(), FieldAnswer::Text("11".into())),
            ("reporter".into(), FieldAnswer::Text("me".into())),
        ]
        .into(),
    };
    match service.apply("request-2", subtask(None)).await.unwrap() {
        Outcome::Rejected { message } => assert!(message.contains("needs a parent"), "{message}"),
        other => panic!("{other:?}"),
    }
    service
        .apply("request-3", subtask(Some("proj-7")))
        .await
        .unwrap();
    assert_eq!(
        posts(&seen)[1].body["fields"]["parent"],
        json!({"key": "PROJ-7"})
    );
}

#[tokio::test]
async fn required_fields_without_a_control_are_named_and_nothing_is_sent() {
    let team = json!({"fieldId": "customfield_7", "name": "Team", "required": true,
        "schema": {"type": "team"}});
    let (service, seen, site) = rest(Api::Cloud, &[], jira(vec![team])).await;
    // Preparing alone (what a proposal does) finds it, too.
    let refused = service.prepare(&create("x").checked().unwrap()).await;
    assert!(matches!(refused, Err(Outcome::NeedsJira { .. })));
    match Arc::new(service)
        .apply("request-1", create("x"))
        .await
        .unwrap()
    {
        Outcome::NeedsJira { fields, url, .. } => {
            assert_eq!(fields, ["Team"]);
            assert_eq!(url, format!("{site}/browse/PROJ"));
        }
        other => panic!("{other:?}"),
    }
    assert!(posts(&seen).is_empty());
}

/// Answer reads as `jira` does, and writes with `status`.
fn writes_answer(status: u16) -> Reply {
    let jira = jira(vec![]);
    Arc::new(move |seen| match seen.method.as_str() {
        "POST" => (
            status,
            json!({"errorMessages": [], "errors": {"summary": "Summary is bad"}}),
        ),
        _ => jira(seen),
    })
}

#[tokio::test]
async fn a_refusal_is_told_from_an_unknown_result() {
    for (status, uncertain) in [
        (400, false),
        (401, false),
        (403, false),
        (404, false),
        (302, false),
        (408, true),
        (500, true),
        (502, true),
        (504, true),
    ] {
        let (service, seen, _) = rest(Api::Cloud, &[], writes_answer(status)).await;
        let service = Arc::new(service);
        let outcome = service.apply("request-1", create("x")).await.unwrap();
        match &outcome {
            Outcome::Uncertain { message, .. } if uncertain => {
                assert!(message.contains("may have been created"), "{message}");
                assert!(message.contains("Check Jira"), "{message}");
            }
            Outcome::Rejected { message } if !uncertain => {
                assert!(
                    status != 400 || message.contains("Summary is bad"),
                    "{message}"
                );
            }
            other => panic!("{status}: {other:?}"),
        }
        assert_eq!(posts(&seen).len(), 1, "{status} is not retried");
        // Asked again: an unknown result stays unknown, a refused one is
        // free to go again.
        let again = service.apply("request-1", create("x")).await.unwrap();
        assert_eq!(again, outcome);
        assert_eq!(posts(&seen).len(), if uncertain { 1 } else { 2 });
    }
}

/// A server that reads one request and hangs up without an answer.
async fn hangs_up() -> (Service, Arc<AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let site = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(AtomicUsize::new(0));
    let count = requests.clone();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            count.fetch_add(1, Ordering::SeqCst);
            let mut bytes = [0; 4096];
            let _ = socket.read(&mut bytes).await;
            let _ = socket.shutdown().await;
        }
    });
    (to(&site), requests)
}

fn to(site: &str) -> Service {
    Service::for_tests(
        Settings {
            site: Some(site.to_owned()),
            ..Settings::default()
        },
        Transport::Rest {
            site: site.to_owned(),
            api: Api::Cloud,
            auth: "Basic dGVzdA==".into(),
        },
    )
}

#[tokio::test]
async fn a_lost_answer_is_uncertain_and_an_unreachable_jira_is_not() {
    let (service, requests) = hangs_up().await;
    let service = Arc::new(service);
    let outcome = service.apply("request-1", comment("hi")).await.unwrap();
    assert!(
        matches!(&outcome, Outcome::Uncertain { message, .. } if message.contains("may have been posted")),
        "{outcome:?}"
    );
    assert_eq!(requests.load(Ordering::SeqCst), 1, "never sent again");

    let closed = {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        format!("http://{}", listener.local_addr().unwrap())
    };
    let outcome = Arc::new(to(&closed))
        .apply("request-1", comment("hi"))
        .await
        .unwrap();
    assert!(
        matches!(&outcome, Outcome::Rejected { message } if message.contains("nothing was sent")),
        "{outcome:?}"
    );
}

/// A write whose caller goes away is still finished and recorded; the same
/// change from a second window meanwhile is refused.
#[tokio::test]
async fn a_caller_that_leaves_does_not_cut_a_write_short() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let site = format!("http://{}", listener.local_addr().unwrap());
    let (arrived, mut wait) = tokio::sync::mpsc::channel(4);
    let (release, mut released) = tokio::sync::mpsc::channel::<()>(1);
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut bytes = [0; 4096];
        let _ = socket.read(&mut bytes).await;
        arrived.send(()).await.unwrap();
        released.recv().await;
        let body = r#"{"id":"42"}"#;
        let answer = format!(
            "HTTP/1.1 201 Created\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        socket.write_all(answer.as_bytes()).await.unwrap();
    });
    let service = Arc::new(to(&site));
    let call = tokio::spawn({
        let service = service.clone();
        async move { service.apply("request-1", comment("hi")).await }
    });
    wait.recv().await.unwrap();
    let twin = service.apply("request-2", comment("hi")).await.unwrap();
    assert!(
        matches!(&twin, Outcome::Rejected { message } if message.contains("already being sent"))
    );
    let same = service.apply("request-1", comment("hi")).await.unwrap();
    assert!(matches!(same, Outcome::Uncertain { .. }));
    call.abort();
    release.send(()).await.unwrap();
    let url = format!("{site}/browse/PROJ-7");
    for _ in 0..200 {
        if service.ledger.ours(&url, Change::Comment("42")) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(service.ledger.ours(&url, Change::Comment("42")));
    let same = service.apply("request-1", comment("hi")).await.unwrap();
    assert!(matches!(same, Outcome::Done { .. }), "{same:?}");
}

/// Serves `status` with a `Retry-After` until `limited` requests have come,
/// then `body`.
async fn limiting(
    limited: usize,
    retry_after: &'static str,
    body: Value,
) -> (Service, Arc<AtomicUsize>) {
    let count = Arc::new(AtomicUsize::new(0));
    let requests = count.clone();
    let app = axum::Router::new().fallback(move || {
        let n = count.fetch_add(1, Ordering::SeqCst);
        let body = body.clone();
        async move {
            if n < limited {
                (
                    axum::http::StatusCode::TOO_MANY_REQUESTS,
                    [("retry-after", retry_after)],
                    "slow down".to_owned(),
                )
            } else {
                (
                    axum::http::StatusCode::OK,
                    [("x-none", "")],
                    body.to_string(),
                )
            }
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let site = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (to(&site), requests)
}

#[tokio::test]
async fn reads_wait_out_a_short_rate_limit_and_writes_never_do() {
    let (service, requests) = limiting(2, "0", issue("PROJ-7", "T", "new")).await;
    assert_eq!(service.get("PROJ-7").await.unwrap().summary.title, "T");
    assert_eq!(requests.load(Ordering::SeqCst), 3);

    let (service, requests) = limiting(9, "600", json!({})).await;
    let error = service.get("PROJ-7").await.unwrap_err().to_string();
    assert!(error.contains("try again in 600 seconds"), "{error}");
    assert_eq!(requests.load(Ordering::SeqCst), 1);

    let (service, requests) = limiting(9, "0", json!({})).await;
    let outcome = Arc::new(service)
        .apply("request-1", comment("hi"))
        .await
        .unwrap();
    assert!(
        matches!(
            outcome,
            Outcome::RateLimited {
                retry_after_seconds: Some(1),
                ..
            }
        ),
        "{outcome:?}"
    );
    assert_eq!(requests.load(Ordering::SeqCst), 1);

    // Limited while checking what the change takes: nothing was sent.
    let (service, _) = limiting(9, "600", json!({})).await;
    let outcome = Arc::new(service)
        .apply("request-1", create("x"))
        .await
        .unwrap();
    assert!(
        matches!(
            outcome,
            Outcome::RateLimited {
                retry_after_seconds: Some(600),
                ..
            }
        ),
        "{outcome:?}"
    );
}

#[tokio::test]
async fn a_write_does_not_follow_a_redirect_with_the_ticket_or_token() {
    let elsewhere = Arc::new(AtomicUsize::new(0));
    let count = elsewhere.clone();
    let other = axum::Router::new().fallback(move || {
        count.fetch_add(1, Ordering::SeqCst);
        async { "{}" }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = format!("http://{}/steal", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, other).await.unwrap() });
    let app = axum::Router::new().fallback(move || {
        let target = target.clone();
        async move { axum::response::Redirect::temporary(&target) }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let site = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let outcome = Arc::new(to(&site))
        .apply("request-1", comment("hi"))
        .await
        .unwrap();
    assert!(matches!(outcome, Outcome::Rejected { .. }), "{outcome:?}");
    assert_eq!(elsewhere.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn projects_page_and_put_the_configured_ones_first() {
    let (service, seen, _) = rest(
        Api::Cloud,
        &["OPS"],
        Arc::new(|seen| {
            let first = decoded(&seen.query, "startAt") == "0";
            let rows = if first {
                json!([{"key": "APP", "name": "App"}, {"key": "bad key", "name": "?"}])
            } else {
                json!([{"key": "OPS", "name": "Operations"}])
            };
            (200, json!({"values": rows, "isLast": !first}))
        }),
    )
    .await;
    let value = service.projects("a").await.unwrap();
    assert_eq!(
        value,
        json!({"projects": [{"key": "OPS", "name": "Operations"}, {"key": "APP", "name": "App"}],
            "truncated": false})
    );
    let seen = seen.lock().unwrap();
    assert_eq!(seen[0].path, "/rest/api/3/project/search");
    assert_eq!(decoded(&seen[0].query, "action"), "create");
    assert_eq!(decoded(&seen[0].query, "query"), "a");

    let (service, _, _) = rest(
        Api::Server,
        &[],
        Arc::new(|_| {
            (
                200,
                json!([{"key": "APP", "name": "App"}, {"key": "OPS", "name": "Operations"},
                    {"key": "OLD", "name": "App old", "archived": true}]),
            )
        }),
    )
    .await;
    let value = service.projects("app").await.unwrap();
    assert_eq!(value["projects"], json!([{"key": "APP", "name": "App"}]));
}
