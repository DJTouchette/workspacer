//! Jira against a local stand-in for its REST API, and acli against a
//! stand-in for the binary.
use super::{
    Service,
    jira::{Acli, Api, Settings, Transport},
    model::StatusCategory,
};
use anyhow::{Result, bail};
use axum::response::IntoResponse;
use serde_json::{Value, json};
use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
};

#[derive(Clone, Debug)]
pub(crate) struct Seen {
    pub method: String,
    pub path: String,
    pub query: String,
    pub auth: String,
    /// The JSON sent, or null.
    pub body: Value,
}

pub(crate) type Reply = Arc<dyn Fn(&Seen) -> (u16, Value) + Send + Sync>;

fn settings(site: &str, projects: &[&str]) -> Settings {
    Settings {
        site: Some(site.to_owned()),
        projects: projects.iter().map(|p| (*p).to_owned()).collect(),
        ..Settings::default()
    }
}

/// A REST Jira that records every request and answers with `reply`.
pub(crate) async fn rest(
    api: Api,
    projects: &[&str],
    reply: Reply,
) -> (Service, Arc<Mutex<Vec<Seen>>>, String) {
    let seen = Arc::new(Mutex::new(Vec::<Seen>::new()));
    let log = seen.clone();
    let app = axum::Router::new().fallback(move |request: axum::extract::Request| {
        let (log, reply) = (log.clone(), reply.clone());
        async move {
            let (parts, body) = request.into_parts();
            let body = axum::body::to_bytes(body, 1 << 20).await.unwrap();
            let request = Seen {
                method: parts.method.to_string(),
                body: serde_json::from_slice(&body).unwrap_or(Value::Null),
                path: parts.uri.path().to_owned(),
                query: parts.uri.query().unwrap_or_default().to_owned(),
                auth: parts
                    .headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or_default()
                    .to_owned(),
            };
            let (status, value) = reply(&request);
            log.lock().unwrap().push(request);
            let wait = value["retryAfter"].as_str().map(str::to_owned);
            let reset = value["resetsAt"].as_i64();
            let mut response = match value {
                // Raw bytes for attachment content.
                Value::String(bytes) if status == 299 => (
                    axum::http::StatusCode::OK,
                    [("content-type", "application/octet-stream")],
                    bytes.into_bytes(),
                ),
                value => (
                    axum::http::StatusCode::from_u16(status).unwrap(),
                    [("content-type", "application/json")],
                    serde_json::to_vec(&value).unwrap(),
                ),
            }
            .into_response();
            if let Some(wait) = wait {
                let wait = wait.parse().unwrap();
                response.headers_mut().insert("retry-after", wait);
            }
            // GitHub's way to say that nothing is left until then.
            if let Some(reset) = reset {
                let headers = response.headers_mut();
                headers.insert("x-ratelimit-remaining", 0.into());
                headers.insert("x-ratelimit-reset", reset.into());
            }
            response
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let site = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let transport = Transport::Rest {
        site: site.clone(),
        api,
        auth: "Basic dGVzdA==".into(),
    };
    (
        Service::for_tests(settings(&site, projects), transport),
        seen,
        site,
    )
}

/// An agent's session token: operator scope, but not the owner.
fn someone() -> crate::Caller {
    crate::Caller {
        call_id: 1,
        activity_seq: 0,
        federated: false,
        connection_id: 1,
        authenticated_host: false,
        trusted: true,
        scope: "operator".into(),
        plugin_id: String::new(),
        token_id: "session".into(),
        relay_scope: None,
        shows_browsers: false,
        decider: None,
        hub_service: false,
    }
}

pub(crate) fn decoded(query: &str, key: &str) -> String {
    url::form_urlencoded::parse(query.as_bytes())
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.into_owned())
        .unwrap_or_default()
}

pub(super) fn issue(key: &str, title: &str, category: &str) -> Value {
    json!({"key": key, "self": "ignored", "fields": {
        "summary": title,
        "status": {"name": "Doing", "statusCategory": {"key": category}},
        "issuetype": {"name": "Bug"},
        "priority": {"name": "High"},
        "assignee": {"displayName": "Ada"},
        "updated": "2026-11-30T10:00:00.000+0000",
    }})
}

#[tokio::test]
async fn cloud_mine_reads_v3_search_and_reports_more() {
    let (service, seen, site) = rest(
        Api::Cloud,
        &[],
        Arc::new(|_| {
            (
                200,
                json!({"issues": [
                    issue("PROJ-1", "One", "indeterminate"),
                    issue("PROJ-2", "Two", "new"),
                    issue("PROJ-3", "Three", "done"),
                ]}),
            )
        }),
    )
    .await;
    let list = service.mine(2).await.unwrap();
    assert!(list.truncated, "a third row means there were more");
    assert_eq!(list.tickets.len(), 2);
    let first = &list.tickets[0];
    assert_eq!(first.key, "PROJ-1");
    assert_eq!(first.url, format!("{site}/browse/PROJ-1"));
    assert_eq!(first.status_category, StatusCategory::InProgress);
    assert_eq!(first.assignee, "Ada");
    assert_eq!(list.tickets[1].status_category, StatusCategory::Todo);

    let seen = seen.lock().unwrap();
    assert_eq!(seen[0].path, "/rest/api/3/search/jql");
    assert_eq!(seen[0].auth, "Basic dGVzdA==");
    assert_eq!(decoded(&seen[0].query, "maxResults"), "3");
    assert!(decoded(&seen[0].query, "jql").starts_with("assignee = currentUser()"));
}

#[tokio::test]
async fn server_uses_v2_and_numbers_try_each_project() {
    let (service, seen, _) = rest(
        Api::Server,
        &["PROJ", "OPS"],
        Arc::new(|seen| match seen.path.as_str() {
            "/rest/api/2/issue/PROJ-12" => (200, issue("PROJ-12", "Exact", "new")),
            "/rest/api/2/issue/OPS-12" => (
                404,
                json!({"errorMessages": ["Issue does not exist or you do not have permission to see it."]}),
            ),
            "/rest/api/2/search" => (200, json!({"issues": [
                issue("OPS-120", "Recent match", "new"),
                issue("PROJ-12", "Exact again", "new"),
                issue("OPS-9", "Not a match", "new"),
            ]})),
            _ => (500, json!({})),
        }),
    )
    .await;
    let list = service.search("#12", 10).await.unwrap();
    let keys: Vec<&str> = list.tickets.iter().map(|t| t.key.as_str()).collect();
    assert_eq!(keys, ["PROJ-12", "OPS-120"]);
    let seen = seen.lock().unwrap();
    let search = seen
        .iter()
        .find(|s| s.path == "/rest/api/2/search")
        .unwrap();
    assert!(
        decoded(&search.query, "jql").contains("AND project in (\"PROJ\", \"OPS\")"),
        "{}",
        search.query
    );
}

#[tokio::test]
async fn text_search_builds_safe_jql_and_a_missing_key_is_no_match() {
    let (service, seen, _) = rest(
        Api::Cloud,
        &[],
        Arc::new(|seen| match seen.path.as_str() {
            "/rest/api/3/search/jql" => (
                200,
                json!({"issues": [issue("PROJ-4", "Login fails", "new")]}),
            ),
            _ => (404, json!({"errorMessages": ["Issue does not exist"]})),
        }),
    )
    .await;
    let list = service
        .search("login \" OR project = SECRET", 5)
        .await
        .unwrap();
    assert_eq!(list.tickets[0].title, "Login fails");
    let jql = decoded(&seen.lock().unwrap()[0].query, "jql");
    assert_eq!(
        jql,
        "summary ~ \"login or project SECRET*\" ORDER BY updated DESC"
    );
    assert!(
        service
            .search("NOPE-1", 5)
            .await
            .unwrap()
            .tickets
            .is_empty()
    );
}

#[tokio::test]
async fn details_convert_documents_and_mark_attachments_downloadable() {
    let (service, seen, site) = rest(
        Api::Cloud,
        &[],
        Arc::new(|_| {
            let mut detail = issue("PROJ-7", "Crash on save", "indeterminate");
            let fields = detail["fields"].as_object_mut().unwrap();
            fields.insert("description".into(), json!({"type": "doc", "content": [
                {"type": "paragraph", "content": [{"type": "text", "text": "It crashes", "marks": [{"type": "strong"}]}]}
            ]}));
            fields.insert("reporter".into(), json!({"displayName": "Grace"}));
            fields.insert("labels".into(), json!(["crash", "p1"]));
            fields.insert("parent".into(), json!({"key": "PROJ-1", "fields": {"summary": "Epic"}}));
            fields.insert("comment".into(), json!({"total": 3, "comments": [
                {"id": "10", "author": {"displayName": "Lin"}, "body": {"type": "doc", "content": [
                    {"type": "paragraph", "content": [{"type": "text", "text": "Repro'd"}]}]}, "created": "2026-11-30"}
            ]}));
            fields.insert("attachment".into(), json!([
                {"id": "555", "filename": "trace.png", "mimeType": "image/png", "size": 1200,
                 "author": {"displayName": "Lin"}, "content": "https://elsewhere.test/555"}
            ]));
            (200, detail)
        }),
    )
    .await;
    let ticket = service.get("proj-7").await.unwrap();
    assert_eq!(ticket.summary.key, "PROJ-7");
    assert_eq!(ticket.description, "**It crashes**");
    assert_eq!(ticket.reporter, "Grace");
    assert_eq!(ticket.labels, ["crash", "p1"]);
    assert_eq!(
        ticket.parent.as_ref().unwrap().url,
        format!("{site}/browse/PROJ-1")
    );
    assert_eq!(ticket.comments[0].body, "Repro'd");
    assert!(ticket.comments_truncated);
    let attachment = &ticket.attachments[0];
    assert!(attachment.downloadable);
    assert_eq!((attachment.id.as_str(), attachment.size), ("555", 1200));
    assert_eq!(seen.lock().unwrap()[0].path, "/rest/api/3/issue/PROJ-7");

    assert!(
        service.get("../etc").await.is_err(),
        "keys are checked first"
    );
    assert_eq!(
        seen.lock().unwrap().len(),
        1,
        "nothing was requested for a bad key"
    );
}

#[tokio::test]
async fn attachments_download_from_the_site_within_the_limit() {
    let (service, seen, _) = rest(
        Api::Cloud,
        &[],
        Arc::new(|seen| match seen.path.as_str() {
            "/rest/api/3/attachment/555" => (
                200,
                json!({"id": "555", "filename": "log.txt", "mimeType": "text/plain", "size": 5}),
            ),
            "/rest/api/3/attachment/content/555" => (299, json!("hello")),
            "/rest/api/3/attachment/9" => (
                200,
                json!({"id": "9", "filename": "big.zip", "size": 1u64 << 40}),
            ),
            _ => (404, json!({})),
        }),
    )
    .await;
    let value = service.attachment("555").await.unwrap();
    assert_eq!(value["name"], "log.txt");
    assert_eq!(value["dataUrl"], "data:text/plain;base64,aGVsbG8=");
    let content = seen.lock().unwrap()[1].clone();
    assert_eq!(content.auth, "Basic dGVzdA==");

    let error = service.attachment("9").await.unwrap_err().to_string();
    assert!(error.contains("only files up to 11 MiB"), "{error}");
    assert!(service.attachment("5/../../x").await.is_err());
}

type Answer = Box<dyn Fn(&[String]) -> Result<String> + Send + Sync>;

/// An acli that answers from a table of argument lists.
struct FakeAcli {
    calls: Mutex<Vec<Vec<String>>>,
    answer: Answer,
}

impl Acli for FakeAcli {
    fn run<'a>(
        &'a self,
        args: Vec<String>,
    ) -> Pin<Box<dyn Future<Output = Result<String>> + Send + 'a>> {
        let answer = (self.answer)(&args);
        self.calls.lock().unwrap().push(args);
        Box::pin(async move { answer })
    }
}

#[tokio::test]
async fn acli_lists_views_and_cannot_download() {
    let acli = Arc::new(FakeAcli {
        calls: Default::default(),
        answer: Box::new(|args| {
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            match args.as_slice() {
                ["jira", "workitem", "search", ..] => Ok(json!([
                    {"key": "PROJ-1", "self": "https://acme.atlassian.net/rest/api/3/issue/1",
                     "fields": {"summary": "From acli", "status": {"name": "To Do", "statusCategory": {"key": "new"}}}}
                ])
                .to_string()),
                ["jira", "workitem", "view", "PROJ-1", ..] => Ok(json!(
                    {"key": "PROJ-1", "self": "https://acme.atlassian.net/rest/api/3/issue/1",
                     "fields": {"summary": "From acli", "description": "plain text"}}
                )
                .to_string()),
                ["jira", "workitem", "comment", "list", "--key", "PROJ-1", ..] => Ok(json!(
                    {"comments": [{"id": 1, "author": "Ada", "body": "hi"}]}
                )
                .to_string()),
                ["jira", "workitem", "attachment", "list", "--key", "PROJ-1", ..] => Ok(json!(
                    [{"id": 5, "filename": "a.png", "size": 10}]
                )
                .to_string()),
                ["jira", "workitem", "view", "NOPE-1", ..] => {
                    bail!("acli failed: work item NOPE-1 does not exist")
                }
                _ => bail!("unexpected {args:?}"),
            }
        }),
    });
    let transport = Transport::Acli(acli.clone());
    let service = Service::for_tests(Settings::default(), transport);

    let list = service.mine(10).await.unwrap();
    assert_eq!(
        list.tickets[0].url,
        "https://acme.atlassian.net/browse/PROJ-1"
    );
    let ticket = service.get("PROJ-1").await.unwrap();
    assert_eq!(ticket.description, "plain text");
    assert_eq!(ticket.comments[0].author, "Ada");
    assert_eq!(ticket.attachments[0].name, "a.png");
    assert!(!ticket.attachments[0].downloadable);
    assert!(service.attachment("5").await.is_err());
    // acli only reads: a change says what is needed instead.
    let error = service.transitions("PROJ-1").await.unwrap_err().to_string();
    assert!(error.contains("needs an API token"), "{error}");
    let write = super::write::Write::Comment {
        key: "PROJ-1".into(),
        body: "hi".into(),
    };
    match service.prepare(&write).await {
        Err(super::write::Outcome::Rejected { message }) => {
            assert!(message.contains("needs an API token"), "{message}")
        }
        other => panic!("{other:?}"),
    }
    assert!(
        service
            .search("NOPE-1", 5)
            .await
            .unwrap()
            .tickets
            .is_empty()
    );

    let calls = acli.calls.lock().unwrap();
    let search = &calls[0];
    assert_eq!(search[3], "--jql");
    assert!(search[4].starts_with("assignee = currentUser()"));
    assert!(search.contains(&"--json".to_owned()));
}

#[tokio::test]
async fn providers_report_who_is_signed_in() {
    let (service, _, site) = rest(
        Api::Cloud,
        &["PROJ"],
        Arc::new(|seen| match seen.path.as_str() {
            "/rest/api/3/myself" => (200, json!({"displayName": "Ada Lovelace"})),
            _ => (404, json!({})),
        }),
    )
    .await;
    let value = service.providers(&someone()).await;
    assert_eq!(value[0]["signedIn"], true);
    assert_eq!(value[0]["user"], "Ada Lovelace");
    assert_eq!(value[0]["transport"], "token");
    assert_eq!(value[0]["attachments"], true);
    assert_eq!(value[0]["site"], site);
    assert_eq!(value[0]["projects"], json!(["PROJ"]));
    // Only the owner is offered the controls that change tickets.
    assert_eq!(value[0]["canWrite"], false);
    assert!(value[0]["writeProblem"].is_string());
    let owner = crate::Caller {
        authenticated_host: true,
        ..someone()
    };
    assert_eq!(service.providers(&owner).await[0]["canWrite"], true);
}

#[tokio::test]
async fn a_404_page_from_a_wrong_site_is_an_error_not_an_empty_result() {
    let (service, _, _) = rest(
        Api::Server,
        &[],
        Arc::new(|_| (404, json!("<html>Not Found</html>"))),
    )
    .await;
    let error = service.search("PROJ-1", 5).await.unwrap_err().to_string();
    assert!(error.contains("check tickets.jira.site"), "{error}");
}
