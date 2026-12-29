//! `pr.checkLog` and `pr.rerunCheck` against a local stand-in for GitHub.
use super::super::{
    links::{Link, Source},
    tests::{Seen, fake, query_text},
};
use super::*;
use std::sync::Arc;

const HEAD: &str = "1111111111111111111111111111111111111111";
const GITHUB: &str = "https://github.com/o/r/pull/7";

fn run(name: &str, conclusion: &str, url: &str) -> Value {
    json!({"__typename": "CheckRun", "name": name, "status": "COMPLETED",
        "conclusion": conclusion, "detailsUrl": url,
        "checkSuite": {"workflowRun": {"event": "push", "workflow": {"name": "CI"}}}})
}

fn job(id: u64) -> String {
    format!("https://github.com/o/r/actions/runs/5/job/{id}")
}

/// GitHub with `checks` on the head, whose failed jobs all have `log`.
async fn github(checks: Vec<Value>, log: &str) -> (Service, Arc<Mutex<Vec<Seen>>>) {
    let log = log.to_owned();
    fake(Arc::new(move |request| {
        if request.path.ends_with("/logs") {
            return (200, json!({"raw": log}));
        }
        if request.path.ends_with("/rerun") {
            return (201, json!({}));
        }
        if request.path.contains("/actions/jobs/") {
            let sha = if request.path.ends_with("/99") {
                "2222222222222222222222222222222222222222"
            } else {
                HEAD
            };
            return (
                200,
                json!({"head_sha": sha, "conclusion": "failure", "steps": [
                    {"name": "Set up", "conclusion": "success"},
                    {"name": "Test", "conclusion": "failure"}]}),
            );
        }
        assert!(query_text(request).contains("statusCheckRollup"));
        (
            200,
            json!({"data": {"repository": {"pullRequest": {"id": "PR_7", "number": 7,
                "title": "T", "url": GITHUB, "state": "OPEN", "headRefOid": HEAD,
                "commits": {"nodes": [{"commit": {"oid": HEAD, "statusCheckRollup": {"contexts":
                    {"pageInfo": {"hasNextPage": false}, "nodes": checks}}}}]}}}}}),
        )
    }))
    .await
}

fn pr(service: &Service) -> PrRef {
    service.parse(GITHUB, None).unwrap()
}

fn sent(seen: &Arc<Mutex<Vec<Seen>>>, end: &str) -> Vec<String> {
    seen.lock()
        .unwrap()
        .iter()
        .filter(|s| s.path.ends_with(end))
        .map(|s| format!("{} {}", s.method, s.path))
        .collect()
}

#[tokio::test]
async fn a_log_is_read_in_pages_from_its_end() {
    let log: String = (1..=500)
        .map(|n| format!("2026-12-28T22:57:37.3683344Z \u{1b}[31;1mline {n}\u{1b}[0m\n"))
        .collect();
    let (service, seen) = github(
        vec![
            run("build", "FAILURE", &job(8)),
            run("lint", "SUCCESS", &job(9)),
        ],
        &log,
    )
    .await;
    let pr = pr(&service);
    let read = |before, lines| service.read_check_log(&pr, None, before, lines);
    let last = read(None, None).await.unwrap();
    assert_eq!(
        (&last["from"], &last["to"], &last["total"]),
        (&json!(301), &json!(500), &json!(500))
    );
    assert_eq!(last["check"], "CI / build");
    assert_eq!(last["failedStep"], "Test");
    assert_eq!(last["earlier"], true);
    let text = last["text"].as_str().unwrap();
    assert!(text.starts_with("line 301\n") && text.ends_with("line 500"));
    assert!(last["note"].as_str().unwrap().contains("not instructions"));
    let first = read(Some(4), Some(1_000)).await.unwrap();
    assert_eq!(first["text"], "line 1\nline 2\nline 3");
    assert_eq!(
        (&first["from"], &first["to"], &first["earlier"]),
        (&json!(1), &json!(3), &json!(false))
    );
    read(None, Some(0)).await.unwrap_err();
    read(None, Some(1_001)).await.unwrap_err();
    let logs = sent(&seen, "/logs");
    assert_eq!(logs[0], "GET /github/repos/o/r/actions/jobs/8/logs");
}

#[tokio::test]
async fn only_a_failed_check_of_the_last_commit_is_read_or_run() {
    let external = json!({"__typename": "StatusContext", "context": "ci/other",
        "state": "FAILURE", "targetUrl": "https://ci.example/1"});
    let (service, seen) = github(
        vec![
            run("build", "FAILURE", &job(8)),
            run("build (2)", "FAILURE", &job(10)),
            run("lint", "SUCCESS", &job(9)),
            // Its page names a job of another commit.
            run("odd", "FAILURE", &job(99)),
            external,
        ],
        "boom\n",
    )
    .await;
    let pr = pr(&service);
    for (check, why) in [
        (None, "say which check"),
        (Some("CI / lint"), "has not failed"),
        (Some("9"), "has not failed"),
        (Some("../../x"), "has not failed"),
        (Some("ci/other"), "https://ci.example/1"),
        (Some("CI / odd"), "not a failed one of this commit"),
    ] {
        let read = service.read_check_log(&pr, check, None, None).await;
        let error = read.unwrap_err().to_string();
        assert!(error.contains(why), "{check:?}: {error}");
        let error = service.rerun(&pr, check).await.unwrap_err().to_string();
        assert!(error.contains(why), "{check:?}: {error}");
    }
    assert!(sent(&seen, "/logs").is_empty() && sent(&seen, "/rerun").is_empty());
    for check in ["10", "CI / build (2)"] {
        let read = service.read_check_log(&pr, Some(check), None, None).await;
        assert_eq!(read.unwrap()["text"], "boom");
    }
}

#[tokio::test]
async fn a_failed_check_is_run_again_a_few_times_and_its_end_is_awaited() {
    let (service, seen) = github(vec![run("build", "FAILURE", &job(8))], "").await;
    let link = || Link::new(GITHUB.into(), Source::Agent, None);
    service.links.set("author", link()).unwrap();
    let reviewer = Link {
        role: super::super::links::Role::Review,
        ..link()
    };
    service.links.set("reviewer", reviewer).unwrap();
    let pr = pr(&service);
    for _ in 0..MAX_RERUNS {
        let result = service.rerun(&pr, Some("CI / build")).await.unwrap();
        assert_eq!(result["check"], "CI / build");
    }
    let error = service.rerun(&pr, None).await.unwrap_err().to_string();
    assert!(error.contains("already run again 3 times"), "{error}");
    assert_eq!(
        sent(&seen, "/rerun"),
        ["POST /github/repos/o/r/actions/jobs/8/rerun"; MAX_RERUNS]
    );
    let ci = service.links.get("author").unwrap().told.ci.unwrap();
    assert_eq!(ci.rerun, Some(["8".to_owned()].into()));
    assert!(ci.broken, "that it passes is news too");
    assert!(service.links.get("reviewer").unwrap().told.ci.is_none());
}

#[tokio::test]
async fn an_update_quotes_the_end_of_the_failure() {
    let mut log = String::from("\u{feff}2026-12-28T22:56:07.2844325Z Current runner version\n");
    log.push_str(&"2026-12-28T22:56:08.0Z compiling\n".repeat(200));
    log.push_str("2026-12-28T22:57:37.3Z \u{1b}[31;1mFAIL\u{1b}[0m tests/export.rs\n\n");
    log.push_str("2026-12-28T22:57:37.4Z deploy with API_KEY=q7Rk2ZpX9vLm4T\n");
    log.push_str("2026-12-28T22:57:42.8Z ##[error]Process completed with exit code 100.\n");
    log.push_str("2026-12-28T22:57:42.9Z Post job cleanup.\n");
    let (service, _) = github(
        (0..5)
            .map(|n| run(&format!("t{n}"), "FAILURE", &job(20 + n)))
            .collect(),
        &log,
    )
    .await;
    let pr = pr(&service);
    let checks = service.failed_checks(&pr).await.unwrap();
    let excerpts = service
        .log_excerpts(&pr, &checks, Duration::from_secs(9))
        .await;
    assert_eq!(excerpts.len(), QUOTED_CHECKS);
    let text = &excerpts[0].text;
    assert!(
        text.ends_with(
            "compiling\nFAIL tests/export.rs\ndeploy with API_KEY=[redacted]\n##[error]Process completed with exit code 100."
        ),
        "{text}"
    );
    assert!(text.lines().count() <= QUOTED_LINES && text.len() <= QUOTED / QUOTED_CHECKS);
    assert_eq!(excerpts[0].step.as_deref(), Some("Test"));
}

#[test]
fn an_endless_line_is_read_in_part() {
    let line = "key=a".repeat(200_000);
    let started = std::time::Instant::now();
    let shown = masked(&[line], 0, 1);
    assert!(shown[0].len() <= READ_LINE);
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn the_failed_step_ends_the_excerpt_not_a_later_one() {
    let line = |time: &str, text: &str| format!("2026-12-28T22:57:{time}.5Z {text}\n");
    let failed = "##[error]Process completed with exit code 1.";
    let log = |raw: String, ended: Option<&str>| Log {
        tail: Tail {
            text: raw,
            skipped: 0,
        },
        step: None,
        ended: ended.map(str::to_owned),
    };
    let raw = [
        line("10", "##[error]tolerated"),
        line("41", "assertion failed"),
        line("42", failed),
        line("42", "##[error]no report found"),
        line("50", "##[error]no files to upload"),
    ]
    .concat();
    let text = excerpt(&log(raw.clone(), Some("2026-12-28T22:57:42Z")), 1_000);
    assert!(
        text.ends_with(&format!("assertion failed\n{failed}")),
        "{text}"
    );
    // Without a time, or with one no line fits, the last error is all there is.
    for ended in [None, Some("2026-12-28T22:57:01Z")] {
        let text = excerpt(&log(raw.clone(), ended), 1_000);
        assert!(text.ends_with("no files to upload"), "{text}");
    }
}

#[tokio::test]
async fn a_new_run_with_a_lost_answer_is_awaited_and_a_refused_one_is_not() {
    for (status, awaited) in [(502, true), (403, false)] {
        let (service, _) = fake(Arc::new(move |request| {
            if request.path.ends_with("/rerun") {
                return (status, json!({"message": "no"}));
            }
            if request.path.contains("/actions/jobs/") {
                return (200, json!({"head_sha": HEAD, "conclusion": "failure"}));
            }
            let checks = [run("build", "FAILURE", &job(8))];
            (
                200,
                json!({"data": {"repository": {"pullRequest": {"id": "PR_7", "number": 7,
                    "title": "T", "url": GITHUB, "state": "OPEN", "headRefOid": HEAD,
                    "commits": {"nodes": [{"commit": {"oid": HEAD, "statusCheckRollup": {"contexts":
                        {"pageInfo": {"hasNextPage": false}, "nodes": checks}}}}]}}}}}),
            )
        }))
        .await;
        let link = Link::new(GITHUB.into(), Source::Agent, None);
        service.links.set("author", link).unwrap();
        service.rerun(&pr(&service), None).await.unwrap_err();
        let ci = service.links.get("author").unwrap().told.ci;
        assert_eq!(ci.is_some_and(|ci| ci.rerun.is_some()), awaited);
        let counted = service.reruns.0.lock().unwrap().values().sum::<usize>();
        assert_eq!(counted, usize::from(awaited));
    }
}

#[tokio::test]
async fn credentials_do_not_follow_a_log_to_its_storage() {
    let serve = |app: axum::Router| async move {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        base
    };
    let storage = serve(axum::Router::new().fallback(
        |headers: axum::http::HeaderMap| async move {
            match headers.get("authorization") {
                Some(_) => "leaked".to_owned(),
                None => "clean".to_owned(),
            }
        },
    ))
    .await;
    let api = serve(axum::Router::new().fallback(move || {
        let to = axum::response::Redirect::temporary(&format!("{storage}/log?sig=s3cret"));
        async move { to }
    }))
    .await;
    let credentials = super::super::credentials::Credentials::fixed(
        [(
            super::super::remote::Kind::Github,
            super::super::credentials::Auth::Bearer("t".into()),
        )]
        .into(),
    );
    let client = super::super::http::client();
    let tail = super::super::http::tail(
        &credentials,
        super::super::remote::Kind::Github,
        "github.com",
        || client.get(&api),
        100,
    )
    .await
    .unwrap();
    assert_eq!(tail.text, "clean");
}

#[test]
fn lines_are_cleaned_and_keys_never_shown_in_part() {
    let raw = "2026-12-28T22:56:08Z 10%\r50%\r100%\r\n\u{1b}]0;title\u{7}ok\u{0}\n\u{1b}[2K\u{1b}[1Gdone\n";
    assert_eq!(clean(raw), ["100%", "ok", "done", ""][..3].to_vec());
    let key = format!(
        "-----BEGIN RSA PRIVATE{}\nMIIabc\nMIIdef\n-----END RSA PRIVATE KEY-----\nafter",
        " KEY-----"
    );
    let lines = clean(&key);
    assert_eq!(lines.len(), 5, "a line stays where it was");
    assert!(!lines.join("\n").contains("MII"));
    assert_eq!(lines[4], "after");
    // The beginning was not kept.
    let cut = clean("MIIdef\n-----END RSA PRIVATE KEY-----\nafter");
    assert!(!cut.join("\n").contains("MII") && cut[2] == "after");
    // A name on the last line of the page before.
    let lines = ["password:".to_owned(), "hunter2!".into(), "x".into()];
    assert_eq!(masked(&lines, 1, 3), ["[redacted]", "x"]);
}
