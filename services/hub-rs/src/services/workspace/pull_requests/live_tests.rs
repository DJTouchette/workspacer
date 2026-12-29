//! GitLab and Gitea against real servers, which a stand-in cannot vouch for.
//! Ignored: they need the servers. Any will do where two people can work on
//! one project, `dj` (owner) and `rev` (may push):
//!
//! ```sh
//! docker run -d -p 3300:3000 docker.io/gitea/gitea     # or gitlab/gitlab-ce
//! WORKSPACER_LIVE='{"gitea": {"site": "http://localhost:3300", "project": "dj/app",
//!   "dj": "/path/dj.token", "rev": "/path/rev.token"}}' \
//!   cargo test --lib live_ -- --ignored
//! ```
use super::{GitProvider, Service, create, links::Links, model::*, remote::Kind};
use crate::services::shell::config::Config;
use serde_json::{Value, json};
use std::{path::Path, process::Command, sync::Arc, time::Duration};

pub(crate) struct Live {
    pub(crate) kind: Kind,
    pub(crate) site: String,
    pub(crate) project: String,
    settings: Value,
    dir: tempfile::TempDir,
}

/// Something no earlier run has used.
pub(crate) fn unique() -> String {
    format!("t{}", chrono::Utc::now().timestamp_micros())
}

impl Live {
    pub(crate) fn new(kind: Kind) -> Self {
        let all = std::env::var("WORKSPACER_LIVE").expect("WORKSPACER_LIVE names the servers");
        let settings = serde_json::from_str::<Value>(&all).unwrap()[kind.id()].clone();
        let text = |key: &str| settings[key].as_str().expect(key).to_owned();
        Self {
            kind,
            site: text("site"),
            project: text("project"),
            dir: tempfile::tempdir().unwrap(),
            settings,
        }
    }

    pub(crate) fn dir(&self) -> &Path {
        self.dir.path()
    }

    /// `who`'s config.yaml, signed in to the server.
    pub(crate) fn config(&self, who: &str) -> Arc<Config> {
        let path = self.dir().join(format!("{who}.yaml"));
        let id = self.kind.id();
        let config = json!({
            "gitServers": {id: {"site": self.site, "tokenFile": self.settings[who]}},
            "tickets": {id: {"projects": [self.project]}},
            "projects": {self.dir().join("clone").to_string_lossy(): {}},
        });
        std::fs::write(&path, config.to_string()).unwrap();
        Arc::new(Config::open(path))
    }

    fn service(&self, who: &str) -> Service {
        Service::new(self.config(who), None, Arc::new(Links::memory()), None)
    }

    fn token(&self, who: &str) -> String {
        let path = self.settings[who].as_str().unwrap();
        std::fs::read_to_string(path).unwrap().trim().to_owned()
    }

    /// What this code has no part in: the server's own API.
    pub(crate) async fn api(&self, who: &str, method: &str, path: &str, body: Value) -> Value {
        let root = match self.kind {
            Kind::Gitlab => format!("/api/v4/projects/{}", super::remote::encode(&self.project)),
            _ => format!("/api/v1/repos/{}", self.project),
        };
        let response = super::http::client()
            .request(
                method.parse().unwrap(),
                format!("{}{root}{path}", self.site),
            )
            .bearer_auth(self.token(who))
            .json(&body)
            .send()
            .await
            .unwrap();
        let status = response.status();
        let text = response.text().await.unwrap();
        assert!(status.is_success(), "{method} {path}: {status} {text}");
        serde_json::from_str(&text).unwrap_or_default()
    }

    /// A clone with `branch` checked out, one new commit on it.
    fn clone(&self, branch: &str) -> std::path::PathBuf {
        let clone = self.dir().join("clone");
        let user = if self.kind == Kind::Gitlab {
            "oauth2"
        } else {
            "dj"
        };
        let url = self
            .site
            .replacen("://", &format!("://{user}:{}@", self.token("dj")), 1);
        let url = format!("{url}/{}.git", self.project);
        git(self.dir(), &["clone", "-q", &url, "clone"]);
        git(&clone, &["config", "user.email", "dj@example.com"]);
        git(&clone, &["config", "user.name", "dj"]);
        git(&clone, &["checkout", "-qb", branch]);
        commit(&clone, branch);
        clone
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "git {args:?}: {error}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn commit(clone: &Path, name: &str) -> String {
    std::fs::write(clone.join(name), "one\ntwo\n").unwrap();
    git(clone, &["add", "."]);
    git(clone, &["commit", "-qm", name, "--allow-empty"]);
    git(clone, &["rev-parse", "HEAD"])
}

fn verdict(verdict: &str, url: &str, commit: &str, body: &str) -> super::review::Submit {
    serde_json::from_value(json!({"url": url, "commit": commit, "verdict": verdict,
        "body": body, "requestId": unique()}))
    .unwrap()
}

/// Read until `done`: a server works some things out after it answered.
async fn until<T, F: Future<Output = T>>(read: impl Fn() -> F, done: impl Fn(&T) -> bool) -> T {
    for _ in 0..90 {
        let value = read().await;
        if done(&value) {
            return value;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    panic!("the server never got there");
}

#[tokio::test]
#[ignore = "needs a real server: see the top of this file"]
async fn live_gitlab_pull_requests() {
    pull_requests(Live::new(Kind::Gitlab)).await;
}

#[tokio::test]
#[ignore = "needs a real server: see the top of this file"]
async fn live_gitea_pull_requests() {
    pull_requests(Live::new(Kind::Gitea)).await;
}

async fn pull_requests(live: Live) {
    let branch = unique();
    let clone = live.clone(&branch);
    let dj = live.service("dj");
    let rev = Arc::new(live.service("rev"));

    // Detected, published, opened; what looks like a command is text.
    let detected = dj.detect(&clone).await.unwrap();
    assert_eq!(detected.problem, None);
    assert_eq!(detected.repo.as_ref().unwrap().display(), live.project);
    let title = format!("Draft of {branch}");
    let request = || create::Request {
        base: None,
        title: &title,
        body: "Why\n\n/close\n/title pwned\n",
        draft: true,
        session: None,
        branch: Some(&branch),
        source: super::links::Source::User,
    };
    let made = create::create(&dj, &clone, request()).await.unwrap();
    assert_eq!(made["created"], true, "{made}");
    let again = create::create(&dj, &clone, request()).await.unwrap();
    assert_eq!(again["created"], false, "{again}");
    let url = made["pullRequest"]["url"].as_str().unwrap().to_owned();
    let pr = dj.parse(&url, None).unwrap();
    assert_eq!(pr.repo, detected.repo.clone().unwrap());

    let head = git(&clone, &["rev-parse", "HEAD"]);
    let details = until(
        || async { dj.pull_request(&pr).await.unwrap() },
        |d| live.kind == Kind::Gitea || d.mergeable.is_some(),
    )
    .await;
    assert_eq!(details.state, State::Draft);
    assert!(details.title.ends_with(&title), "{}", details.title);
    assert!(details.body.unwrap().contains("title pwned"));
    assert_eq!(details.source_branch, branch);
    assert_eq!(details.target_branch, "main");
    assert_eq!(details.author, "dj");
    assert_eq!(details.head_commit.as_deref(), Some(head.as_str()));
    // Gitea does not say of a draft.
    let clean = (live.kind != Kind::Gitea).then_some(Mergeable::Clean);
    assert_eq!(details.mergeable, clean);
    assert_eq!(details.review_decision, None);
    assert_eq!(details.reviews, Some(vec![]));
    assert_eq!(details.checks.unwrap().state, CheckState::None);

    // Found by branch, number, words.
    let (_, found) = dj.for_cwd(&clone).await.unwrap();
    assert_eq!(found.unwrap().number, pr.number);
    for query in [pr.number.to_string(), branch.clone(), String::new()] {
        let (_, found) = dj.search(&clone, &query, 20).await.unwrap();
        assert!(found.iter().any(|p| p.url == url), "{query}");
    }

    // CI, posted by another service.
    let states = match live.kind {
        Kind::Gitlab => ["failed", "success"],
        _ => ["failure", "success"],
    };
    for (state, name) in states.iter().zip(["lint", "build"]) {
        let body = json!({"state": state, "context": name, "name": name,
            "target_url": "https://ci.example/1"});
        live.api("dj", "POST", &format!("/statuses/{head}"), body)
            .await;
    }
    let checks = dj.pull_request(&pr).await.unwrap().checks.unwrap();
    assert_eq!(checks.state, CheckState::Failing);
    assert_eq!(checks.failing[0].name, "lint");
    assert_eq!(
        checks.failing[0].url.as_deref(),
        Some("https://ci.example/1")
    );

    // Asked to review: it is in the reviewer's list, and in its author's.
    match live.kind {
        Kind::Gitlab => {
            let members = live.api("rev", "GET", "/users?search=rev", json!({})).await;
            let ids = json!({"reviewer_ids": [members[0]["id"]]});
            live.api("dj", "PUT", &format!("/merge_requests/{}", pr.number), ids)
                .await;
        }
        _ => {
            let path = format!("/pulls/{}/requested_reviewers", pr.number);
            live.api("dj", "POST", &path, json!({"reviewers": ["rev"]}))
                .await;
        }
    }
    let listed = |service: Arc<Service>, list: &'static str| {
        let url = url.clone();
        async move {
            let inbox = super::inbox::inbox(&service, Default::default())
                .await
                .unwrap();
            assert_eq!(inbox["sources"][0].get("error"), None, "{inbox}");
            let rows = inbox[list].as_array().unwrap().clone();
            rows.into_iter().find(|row| row["url"] == url.as_str())
        }
    };
    let row = until(|| listed(rev.clone(), "review"), Option::is_some)
        .await
        .unwrap();
    assert_eq!(row["checks"]["state"], "failing", "{row}");
    assert_eq!(row["sourceBranch"], branch.as_str());
    let dj = Arc::new(dj);
    assert!(listed(dj.clone(), "mine").await.is_some());
    assert!(listed(dj.clone(), "review").await.is_none());

    // The conversation, both ways, commands in it as text.
    let said = rev.comment(&pr, "Looks close\n/close").await.unwrap();
    assert!(dj.posted_by_us(&pr, "", &said.id) || rev.posted_by_us(&pr, "", &said.id));
    let threads = dj.threads(&pr).await.unwrap();
    let thread = threads
        .threads
        .iter()
        .find(|t| t.comments.iter().any(|c| c.id == said.id))
        .unwrap();
    assert_eq!(thread.comments[0].author, "rev");
    assert!(
        thread.comments[0]
            .url
            .as_ref()
            .unwrap()
            .starts_with(&live.site)
    );
    let answer = dj.reply(&pr, &thread.id, "Thanks").await.unwrap();
    let threads = dj.threads(&pr).await.unwrap();
    let thread = threads.threads.iter().find(|t| t.id == thread.id).unwrap();
    assert_eq!(thread.comments.last().unwrap().id, answer.id);
    assert_eq!(dj.pull_request(&pr).await.unwrap().state, State::Draft);

    // A comment on a line, answered and resolved.
    match live.kind {
        Kind::Gitlab => {
            let node = live
                .api(
                    "dj",
                    "GET",
                    &format!("/merge_requests/{}", pr.number),
                    json!({}),
                )
                .await;
            let refs = &node["diff_refs"];
            let body = json!({"body": "Rename this", "position": {"position_type": "text",
                "base_sha": refs["base_sha"], "start_sha": refs["start_sha"],
                "head_sha": refs["head_sha"], "new_path": branch, "new_line": 2}});
            let path = format!("/merge_requests/{}/discussions", pr.number);
            live.api("rev", "POST", &path, body).await;
        }
        _ => {
            let body = json!({"event": "COMMENT", "body": "", "comments": [
                {"path": branch, "new_position": 2, "body": "Rename this"}]});
            live.api(
                "rev",
                "POST",
                &format!("/pulls/{}/reviews", pr.number),
                body,
            )
            .await;
        }
    }
    let on_line = |threads: Threads| {
        threads
            .threads
            .into_iter()
            .find(|t| t.path.is_some())
            .unwrap()
    };
    let thread = on_line(dj.threads(&pr).await.unwrap());
    assert_eq!(
        (thread.path.as_deref(), thread.line),
        (Some(branch.as_str()), Some(2))
    );
    assert!(thread.resolvable && !thread.resolved);
    dj.reply(&pr, &thread.id, "Done").await.unwrap();
    for resolved in [true, false, true] {
        dj.set_resolved(&pr, &thread.id, resolved).await.unwrap();
        let thread = on_line(dj.threads(&pr).await.unwrap());
        assert_eq!(thread.resolved, resolved);
        assert_eq!(thread.comments.len(), 2);
        assert_eq!(thread.comments[1].body, "Done");
    }

    // Reviews: only of the commit that was read.
    let submit = |v: &str, commit: &str, body: &str| {
        super::review::submit(
            rev.clone(),
            super::review::tests::caller(),
            verdict(v, &url, commit, body),
        )
    };
    let old = head.clone();
    let head = commit(&clone, "more");
    git(&clone, &["push", "-q", "origin", &branch]);
    until(
        || async { dj.pull_request(&pr).await.unwrap().head_commit },
        |now| now.as_deref() == Some(head.as_str()),
    )
    .await;
    let moved = submit("approve", &old, "").await.unwrap();
    assert_eq!(
        (&moved["status"], &moved["head"]),
        (&json!("moved"), &json!(head))
    );
    let sent = submit("request-changes", &head, "Not yet\n/close")
        .await
        .unwrap();
    assert_eq!(sent, json!({"status": "submitted"}));
    let details = dj.pull_request(&pr).await.unwrap();
    assert_eq!(details.review_decision, Some(Decision::ChangesRequested));
    assert_eq!(details.state, State::Draft);
    let sent = submit("comment", &head, "One more thing").await.unwrap();
    assert_eq!(sent, json!({"status": "submitted"}));
    let sent = submit("approve", &head, "Good now").await.unwrap();
    assert_eq!(sent, json!({"status": "submitted"}));
    let details = dj.pull_request(&pr).await.unwrap();
    assert_eq!(
        details.review_decision,
        Some(Decision::Approved),
        "{:?}",
        details.reviews
    );
    let read = dj.read(&pr).await.unwrap();
    assert!(read.details.is_some());
    // The text is where the provider keeps it: in the review or as a comment.
    let reviews = read.details.unwrap().reviews.unwrap();
    let texts: Vec<_> = reviews
        .iter()
        .map(|r| &r.body)
        .chain(
            read.threads
                .threads
                .iter()
                .flat_map(|t| &t.comments)
                .map(|c| &c.body),
        )
        .collect();
    for text in ["Not yet", "One more thing", "Good now"] {
        assert!(texts.iter().any(|t| t.contains(text)), "{text}: {texts:?}");
    }
    assert!(!texts.iter().any(|t| t.contains("submit_review")));
    assert!(
        listed(rev.clone(), "review").await.is_none(),
        "it is reviewed"
    );

    // The head is fetched from the ref the provider keeps.
    let from = with_provider!(dj, live.kind, |p| p.head(&pr).await).unwrap();
    let remote = git(&clone, &["remote", "get-url", "origin"]);
    let at = super::checkout::head_of(&pr, &from.from, &remote).unwrap();
    git(&clone, &["fetch", "-q", &at.url, &at.reference]);
    assert_eq!(git(&clone, &["rev-parse", "FETCH_HEAD"]), head);

    // Ready, then in conflict, then closed.
    let (path, method) = match live.kind {
        Kind::Gitlab => (format!("/merge_requests/{}", pr.number), "PUT"),
        _ => (format!("/pulls/{}", pr.number), "PATCH"),
    };
    live.api("dj", method, &path, json!({"title": title})).await;
    until(
        || async { dj.pull_request(&pr).await.unwrap() },
        |d| d.state == State::Open && d.mergeable == Some(Mergeable::Clean),
    )
    .await;
    git(&clone, &["checkout", "-q", "main"]);
    std::fs::write(clone.join(&branch), "other\n").unwrap();
    git(&clone, &["add", "."]);
    git(&clone, &["commit", "-qm", "clash"]);
    git(&clone, &["push", "-q", "origin", "main"]);
    until(
        || async { dj.pull_request(&pr).await.unwrap().mergeable },
        |m| *m == Some(Mergeable::Conflicts),
    )
    .await;
    let body = match live.kind {
        Kind::Gitlab => json!({"state_event": "close"}),
        _ => json!({"state": "closed"}),
    };
    live.api("dj", method, &path, body).await;
    let details = dj.pull_request(&pr).await.unwrap();
    assert_eq!((details.state, details.mergeable), (State::Closed, None));

    // Another person's server never sees the token.
    let stranger = dj.parse("https://git.example.com/a/b/-/merge_requests/1", None);
    let error = dj.pull_request(&stranger.unwrap()).await.unwrap_err();
    assert!(error.to_string().contains("gitServers"), "{error}");
    let missing = dj.parse(&url.replace(&format!("/{}", pr.number), "/999999"), None);
    let error = dj.pull_request(&missing.unwrap()).await.unwrap_err();
    assert!(error.to_string().contains("404"), "{error}");
}

/// Merging, drafts, job logs and new runs, on a server with an Actions runner
/// labelled `host`. It protects the project's `main` branch for a while.
#[tokio::test]
#[ignore = "needs a real server: see the top of this file"]
async fn live_gitea_merges_and_check_logs() {
    use super::{
        merge::{Merge, mark_ready, merge},
        review::tests::caller,
    };
    let live = Live::new(Kind::Gitea);
    let dj = Arc::new(live.service("dj"));
    let branches = [unique(), unique()];
    let clone = live.clone(&branches[0]);
    let open = async |branch: &str, draft: bool| {
        let request = create::Request {
            base: None,
            title: branch,
            body: "",
            draft,
            session: None,
            branch: Some(branch),
            source: super::links::Source::User,
        };
        let made = create::create(&dj, &clone, request).await.unwrap();
        let url = made["pullRequest"]["url"].as_str().unwrap().to_owned();
        dj.parse(&url, None).unwrap()
    };
    let order = |url: String, action: &str, commit: &str| -> Merge {
        serde_json::from_value(
            json!({"url": url, "action": action, "commit": commit, "method": "squash",
            "target": "main", "requestId": unique()}),
        )
        .unwrap()
    };

    let left = live.api("dj", "GET", "/branch_protections", Value::Null);
    if left.await.as_array().is_some_and(|rules| !rules.is_empty()) {
        // By a run that failed.
        live.api("dj", "DELETE", "/branch_protections/main", Value::Null)
            .await;
    }
    // Gitea refuses any while it looks for conflicts, as after a change.
    let ordered = async |pr: &super::PrRef, action: &str, commit: &str| {
        let ask = || merge(dj.clone(), caller(), order(pr.url(), action, commit));
        let busy = |e: &anyhow::Error| e.to_string().contains("try again later");
        let done = until(ask, |done| !done.as_ref().is_err_and(busy)).await;
        done.unwrap()["status"].as_str().unwrap().to_owned()
    };
    // A draft is no merge; made ready, it is one, of this commit only.
    let pr = open(&branches[0], true).await;
    let head = git(&clone, &["rev-parse", "HEAD"]);
    let options = async || dj.merge_options(&pr).await.unwrap().unwrap();
    let draft = options().await;
    assert_eq!(
        (draft.state, draft.can_mark_ready),
        (MergeState::Draft, true)
    );
    let ready = json!({"url": pr.url(), "commit": head, "requestId": unique()});
    let ready = mark_ready(dj.clone(), caller(), serde_json::from_value(ready).unwrap()).await;
    assert_eq!(ready.unwrap()["status"], "ready");
    let options = until(options, |o| o.state == MergeState::Ready).await;
    assert_eq!(options.methods.len(), 3, "{options:?}");
    let other = "1".repeat(40);
    let moved = merge(dj.clone(), caller(), order(pr.url(), "now", &other)).await;
    assert_eq!(moved.unwrap()["status"], "moved");
    // Gitea itself refuses a commit that is not the head.
    let stale = super::MergeOrder {
        commit: &other,
        method: MergeMethod::Squash,
        later: false,
    };
    dj.gitea.merge(&pr, &options, &stale).await.unwrap_err();
    assert_eq!(ordered(&pr, "now", &head).await, "merged");
    assert_eq!(dj.pull_request(&pr).await.unwrap().state, State::Merged);

    // Not while a required check is missing: then it is left to Gitea.
    let rule = json!({"rule_name": "main", "enable_status_check": true,
        "status_check_contexts": ["ci / test*"], "enable_push": true});
    live.api("dj", "POST", "/branch_protections", rule).await;
    git(&clone, &["checkout", "-qb", &branches[1]]);
    std::fs::create_dir_all(clone.join(".gitea/workflows")).unwrap();
    let flow = format!(
        "name: ci\non: pull_request\njobs:\n  test:\n    runs-on: host\n    steps:\n      - name: Unit\n        run: |\n          if [ -f /tmp/{0} ]; then exit 0; fi\n          touch /tmp/{0}\n          echo DB_PASSWORD=hunter22\n          echo it went boom\n          exit 3\n",
        branches[1]
    );
    std::fs::write(clone.join(".gitea/workflows/ci.yml"), flow).unwrap();
    let head = commit(&clone, &branches[1]);
    let pr = open(&branches[1], false).await;
    let options = async || dj.merge_options(&pr).await.unwrap().unwrap();
    let blocked = until(options, |o| o.state == MergeState::Blocked).await;
    assert!(blocked.can_schedule && blocked.scheduled.is_none());
    let now = merge(dj.clone(), caller(), order(pr.url(), "now", &head)).await;
    assert_eq!(now.unwrap()["status"], "blocked");
    // An administrator's own merge is refused too, without force.
    let direct = super::MergeOrder {
        commit: &head,
        method: MergeMethod::Squash,
        later: false,
    };
    dj.gitea.merge(&pr, &blocked, &direct).await.unwrap_err();
    for (action, status, left) in [
        ("when-ready", "scheduled", true),
        ("cancel", "cancelled", false),
        ("when-ready", "scheduled", true),
    ] {
        assert_eq!(ordered(&pr, action, &head).await, status);
        let options = options().await;
        assert_eq!(
            options.scheduled.map(|s| s.by),
            left.then(|| "dj".to_owned())
        );
    }

    // The check fails the first time, with a log; run again it passes, and
    // Gitea merges by itself.
    let failing = |pr: &PullRequest| pr.checks.as_ref().is_some_and(|c| c.settled());
    let read = until(|| async { dj.pull_request(&pr).await.unwrap() }, failing).await;
    let checks = read.checks.unwrap();
    assert_eq!(checks.state, CheckState::Failing, "{checks:?}");
    let log = dj.read_check_log(&pr, None, None, None).await.unwrap();
    let text = log["text"].as_str().unwrap();
    assert!(text.contains("it went boom"), "{log}");
    assert!(!text.contains("hunter22"), "{log}");
    assert_eq!(log["failedStep"], "Unit", "{log}");
    let excerpts = dj.log_excerpts(&pr, &checks, Duration::from_secs(20)).await;
    assert!(excerpts[0].text.contains("it went boom"));
    dj.rerun(&pr, None).await.unwrap();
    let merged = |pr: &PullRequest| pr.state == State::Merged;
    until(|| async { dj.pull_request(&pr).await.unwrap() }, merged).await;
    live.api("dj", "DELETE", "/branch_protections/main", Value::Null)
        .await;
    // The other tests here know of no checks.
    let flow = "/contents/.gitea/workflows/ci.yml";
    let file = live.api("dj", "GET", flow, Value::Null).await;
    let gone = json!({"sha": file["sha"], "message": "Remove the workflow"});
    live.api("dj", "DELETE", flow, gone).await;
}

/// The same on GitLab, with a runner that takes jobs without a tag and runs
/// them in a shell. It changes the project's merge settings for a while.
#[tokio::test]
#[ignore = "needs a real server: see the top of this file"]
async fn live_gitlab_merges_and_check_logs() {
    use super::{
        merge::{Merge, mark_ready, merge},
        review::tests::caller,
    };
    let live = Live::new(Kind::Gitlab);
    let dj = Arc::new(live.service("dj"));
    let branches = [unique(), unique()];
    let clone = live.clone(&branches[0]);
    let open = async |branch: &str, draft: bool| {
        let request = create::Request {
            base: None,
            title: branch,
            body: "",
            draft,
            session: None,
            branch: Some(branch),
            source: super::links::Source::User,
        };
        let made = create::create(&dj, &clone, request).await.unwrap();
        let url = made["pullRequest"]["url"].as_str().unwrap().to_owned();
        dj.parse(&url, None).unwrap()
    };
    let order = |url: String, action: &str, commit: &str| -> Merge {
        serde_json::from_value(
            json!({"url": url, "action": action, "commit": commit, "method": "squash",
            "target": "main", "requestId": unique()}),
        )
        .unwrap()
    };

    // Left on by a run that failed.
    let rule = json!({"only_allow_merge_if_pipeline_succeeds": false});
    live.api("dj", "PUT", "", rule).await;
    let pr = open(&branches[0], true).await;
    let head = git(&clone, &["rev-parse", "HEAD"]);
    let options = async || dj.merge_options(&pr).await.unwrap().unwrap();
    let draft = until(options, |o| o.state == MergeState::Draft).await;
    assert!(draft.can_mark_ready);
    let ready = json!({"url": pr.url(), "commit": head, "requestId": unique()});
    let ready = mark_ready(dj.clone(), caller(), serde_json::from_value(ready).unwrap()).await;
    assert_eq!(ready.unwrap()["status"], "ready");
    let options = until(options, |o| o.state == MergeState::Ready).await;
    assert_eq!(options.methods.len(), 2, "{options:?}");
    let other = "1".repeat(40);
    let stale = super::MergeOrder {
        commit: &other,
        method: MergeMethod::Squash,
        later: false,
    };
    dj.gitlab.merge(&pr, &options, &stale).await.unwrap_err();
    let done = merge(dj.clone(), caller(), order(pr.url(), "now", &head)).await;
    assert_eq!(done.unwrap()["status"], "merged");

    let rule = json!({"only_allow_merge_if_pipeline_succeeds": true});
    live.api("dj", "PUT", "", rule).await;
    git(&clone, &["checkout", "-qb", &branches[1]]);
    // Each commit's job fails the first time.
    let flow = "unit:\n  rules:\n    - if: $CI_PIPELINE_SOURCE == \"merge_request_event\"\n  script:\n    - if [ -f /tmp/$CI_COMMIT_SHA ]; then exit 0; fi\n    - touch /tmp/$CI_COMMIT_SHA\n    - sleep 25\n    - echo DB_PASSWORD=hunter22\n    - echo it went boom\n    - exit 3\n";
    std::fs::write(clone.join(".gitlab-ci.yml"), flow).unwrap();
    let head = commit(&clone, &branches[1]);
    let pr = open(&branches[1], false).await;
    let options = async || dj.merge_options(&pr).await.unwrap().unwrap();
    until(options, |o| {
        o.state == MergeState::Blocked && o.can_schedule
    })
    .await;
    let now = merge(dj.clone(), caller(), order(pr.url(), "now", &head)).await;
    assert_eq!(now.unwrap()["status"], "blocked");
    for (action, status, left) in [
        ("when-ready", "scheduled", true),
        ("cancel", "cancelled", false),
        ("when-ready", "scheduled", true),
    ] {
        let done = merge(dj.clone(), caller(), order(pr.url(), action, &head)).await;
        assert_eq!(done.unwrap()["status"], status);
        let options = options().await;
        assert_eq!(
            options.scheduled.map(|s| s.by),
            left.then(|| "dj".to_owned())
        );
    }
    // A push takes it back.
    let head = commit(&clone, "more");
    git(&clone, &["push", "-q", "origin", &branches[1]]);
    let moved = |o: &MergeOptions| o.head == head && o.scheduled.is_none();
    until(options, moved).await;

    let failing = |pr: &PullRequest| pr.checks.as_ref().is_some_and(|c| c.settled());
    let read = async || dj.pull_request(&pr).await.unwrap();
    let checks = loop {
        let now = until(read, failing).await;
        if now.head_commit.as_deref() == Some(&head) {
            break now.checks.unwrap();
        }
    };
    assert_eq!(checks.state, CheckState::Failing, "{checks:?}");
    let log = dj.read_check_log(&pr, None, None, None).await.unwrap();
    let text = log["text"].as_str().unwrap();
    assert!(text.contains("it went boom") && !text.contains("hunter22"));
    dj.rerun(&pr, None).await.unwrap();
    let passing = |pr: &PullRequest| {
        let state = pr.checks.as_ref().map(|c| c.state);
        state == Some(CheckState::Passing)
    };
    until(read, passing).await;
    until(options, |o| o.state == MergeState::Ready).await;
    let done = merge(dj.clone(), caller(), order(pr.url(), "now", &head)).await;
    assert_eq!(done.unwrap()["status"], "merged");
    let rule = json!({"only_allow_merge_if_pipeline_succeeds": false});
    live.api("dj", "PUT", "", rule).await;
    let file = "/repository/files/.gitlab-ci.yml";
    let gone = json!({"branch": "main", "commit_message": "Remove the pipeline"});
    live.api("dj", "DELETE", file, gone).await;
}
