//! `pr.draft` and `pr.create` against real repositories (a local bare
//! repository stands in for the remote) and a local stand-in for the
//! provider APIs.
use super::super::tests::{Seen, fake, git, query_text};
use super::*;
use crate::services::workspace::pull_requests::model::State;
use serde_json::json;
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

const BRANCH: &str = "feature/login";

/// A clone-like work tree whose `origin` reads as GitHub but pushes to a
/// local bare repository, with `origin/HEAD` naming `main`.
struct Repos {
    _dir: tempfile::TempDir,
    work: PathBuf,
    origin: PathBuf,
}

fn commit(dir: &Path, file: &str, message: &str) {
    std::fs::write(dir.join(file), message).unwrap();
    git(dir, &["add", file]);
    git(
        dir,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "-m",
            message,
        ],
    );
}

fn rev(dir: &Path, reference: &str) -> Option<String> {
    let output = std::process::Command::new("git")
        .current_dir(dir)
        .args(["rev-parse", "--verify", "--quiet", reference])
        .output()
        .unwrap();
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn bare(path: &Path) {
    std::fs::create_dir_all(path).unwrap();
    git(path, &["init", "-q", "--bare", "-b", "main"]);
}

/// Add `name` reading as `url` and pushing to a new bare repository.
fn remote(work: &Path, name: &str, url: &str, store: &Path) {
    bare(store);
    git(work, &["remote", "add", name, url]);
    git(
        work,
        &[
            "config",
            &format!("remote.{name}.pushurl"),
            store.to_str().unwrap(),
        ],
    );
}

fn repos(url: &str) -> Repos {
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join("work");
    let origin = dir.path().join("origin.git");
    std::fs::create_dir_all(&work).unwrap();
    git(&work, &["init", "-q", "-b", "main"]);
    commit(&work, "README.md", "Initial commit");
    remote(&work, "origin", url, &origin);
    git(&work, &["push", "-q", "origin", "main"]);
    git(&work, &["update-ref", "refs/remotes/origin/main", "main"]);
    git(
        &work,
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ],
    );
    git(&work, &["checkout", "-q", "-b", BRANCH]);
    commit(&work, "login.rs", "Add login page");
    Repos {
        _dir: dir,
        work,
        origin,
    }
}

fn github_repos() -> Repos {
    repos("git@github.com:o/r.git")
}

fn node(number: u64, branch: &str) -> Value {
    json!({"id": "PR", "number": number, "title": "Add login page",
        "url": format!("https://github.com/o/r/pull/{number}"), "state": "OPEN", "isDraft": false,
        "headRefName": branch, "baseRefName": "main", "author": {"login": "dj"},
        "isCrossRepository": false, "headRepositoryOwner": {"login": "o"}})
}

/// GitHub answering branch lookups with `lookups` in turn (the last one
/// repeats) and a create with `created`.
fn github(
    lookups: Vec<Vec<Value>>,
    created: Result<Value, &'static str>,
) -> super::super::tests::Reply {
    let calls = Arc::new(AtomicUsize::new(0));
    Arc::new(move |request: &Seen| {
        let query = query_text(request);
        if query.contains("pullRequests(") {
            let at = calls.fetch_add(1, Ordering::SeqCst).min(lookups.len() - 1);
            (
                200,
                json!({"data": {"repository": {"pullRequests": {"nodes": lookups[at]}}}}),
            )
        } else if query.contains("createPullRequest") {
            match &created {
                Ok(node) => (
                    200,
                    json!({"data": {"createPullRequest": {"pullRequest": node}}}),
                ),
                Err(message) => (200, json!({"errors": [{"message": message}]})),
            }
        } else if query.contains("defaultBranchRef") {
            (
                200,
                json!({"data": {"repository": {"defaultBranchRef": {"name": "main"}}}}),
            )
        } else {
            (200, json!({"data": {"repository": {"id": "R_1"}}}))
        }
    })
}

fn request<'a>(title: &'a str) -> Request<'a> {
    Request {
        title,
        body: "Adds the login page.",
        base: None,
        draft: false,
        session: None,
        source: Source::User,
        branch: None,
    }
}

fn caller(trusted: bool, scope: &str) -> Caller {
    Caller {
        call_id: 1,
        activity_seq: 0,
        federated: false,
        connection_id: 1,
        authenticated_host: trusted,
        trusted,
        scope: scope.into(),
        plugin_id: String::new(),
        token_id: String::new(),
        relay_scope: None,
        shows_browsers: false,
        decider: None,
        hub_service: false,
    }
}

fn writes(seen: &Arc<Mutex<Vec<Seen>>>) -> Vec<String> {
    seen.lock()
        .unwrap()
        .iter()
        .map(|s| query_text(s).to_owned())
        .collect()
}

#[test]
fn names_that_read_as_options_or_revisions_are_refused() {
    for bad in [
        "",
        "--upload-pack=x",
        "-f",
        "/abs",
        ".hidden",
        "a..b",
        "a@{1}",
        "a b",
        "a\tb",
        "a\nb",
        "a\u{7f}b",
        "a~1",
        "a^",
        "a:b",
        "a?",
        "a*",
        "a[0]",
        "a\\b",
        "a//b",
        "a/.b",
        "trailing/",
        "trailing.",
        "x.lock",
        "@",
    ] {
        assert!(check_name(bad, "base").is_err(), "{bad:?}");
    }
    for good in ["main", "feature/login", "release-1.2", "user_x/fix-2", "v2"] {
        check_name(good, "base").unwrap();
    }
    assert!(check_title("").is_err());
    assert!(check_title("two\nlines").is_err());
    assert!(check_title(&"x".repeat(TITLE_MAX + 1)).is_err());
    assert_eq!(check_title("  Add login  ").unwrap(), "Add login");
    assert!(check_body(&"x".repeat(BODY_MAX + 1)).is_err());
}

#[test]
fn publishing_names_exactly_one_branch_and_never_forces() {
    assert_eq!(
        git::publish_args("origin", BRANCH, true),
        [
            "push",
            "--receive-pack=git-receive-pack",
            "--recurse-submodules=no",
            "-u",
            "origin",
            "refs/heads/feature/login:refs/heads/feature/login"
        ]
    );
    assert_eq!(
        git::publish_args("upstream", "main", false),
        [
            "push",
            "--receive-pack=git-receive-pack",
            "--recurse-submodules=no",
            "upstream",
            "refs/heads/main:refs/heads/main"
        ]
    );
    // A commit that was shown is itself the source, whatever the branch is by then.
    let commit = "a".repeat(40);
    assert_eq!(
        git::publish_commit_args("origin", &commit, BRANCH)[3..],
        [
            "origin".to_owned(),
            format!("{commit}:refs/heads/feature/login")
        ]
    );
    let argv = git::publish_args("origin", BRANCH, true).join(" ");
    assert!(!argv.contains("force") && !argv.contains('+'), "{argv}");
}

#[tokio::test]
async fn refusals_come_before_any_push_or_provider_call() {
    let repos = github_repos();
    let (service, seen) = fake(github(vec![vec![]], Ok(node(9, BRANCH)))).await;
    let refused = |result: Result<Value>| result.unwrap_err().to_string();

    // A base that reads as an option never reaches git.
    let mut bad = request("Add login page");
    bad.base = Some("--upload-pack=touch /tmp/x");
    assert!(refused(create(&service, &repos.work, bad).await).contains("not a valid branch name"));

    // The branch as its own base.
    let mut own = request("Add login page");
    own.base = Some(BRANCH);
    assert!(refused(create(&service, &repos.work, own).await).contains("its own base"));

    // Nothing the base lacks.
    git(&repos.work, &["checkout", "-q", "-b", "empty", "main"]);
    assert!(
        refused(create(&service, &repos.work, request("Empty")).await)
            .contains("Nothing to propose")
    );

    // The default branch itself.
    git(&repos.work, &["checkout", "-q", "main"]);
    assert!(
        refused(create(&service, &repos.work, request("Main")).await).contains("default branch")
    );

    // A detached HEAD.
    git(&repos.work, &["checkout", "-q", "--detach", BRANCH]);
    assert!(refused(create(&service, &repos.work, request("Detached")).await).contains("detached"));

    assert!(writes(&seen).is_empty(), "{:?}", writes(&seen));
    assert_eq!(rev(&repos.origin, &format!("refs/heads/{BRANCH}")), None);
    assert_eq!(rev(&repos.origin, "refs/heads/empty"), None);
}

#[tokio::test]
async fn an_open_pull_request_for_the_branch_is_returned_not_duplicated_and_new_commits_are_pushed()
{
    let repos = github_repos();
    let (service, seen) = fake(github(vec![vec![node(7, BRANCH)]], Ok(node(9, BRANCH)))).await;
    let reply = create(&service, &repos.work, request("Add login page"))
        .await
        .unwrap();
    assert_eq!(reply["created"], false);
    assert_eq!(reply["number"], 7);
    assert_eq!(reply["url"], "https://github.com/o/r/pull/7");
    assert!(
        !writes(&seen)
            .iter()
            .any(|q| q.contains("createPullRequest"))
    );
    assert_eq!(
        (reply["published"].clone(), reply["pushed"].clone()),
        (json!(true), json!(true))
    );
    assert_eq!(
        rev(&repos.origin, &format!("refs/heads/{BRANCH}")),
        rev(&repos.work, "HEAD"),
    );
    // An agent commits a fix and asks again: the fix reaches the remote.
    commit(&repos.work, "fix.rs", "Fix the login redirect");
    let again = create(&service, &repos.work, request("Add login page"))
        .await
        .unwrap();
    assert_eq!(
        (again["created"].clone(), again["number"].clone()),
        (json!(false), json!(7))
    );
    assert_eq!(
        (again["published"].clone(), again["pushed"].clone()),
        (json!(false), json!(true))
    );
    assert_eq!(
        rev(&repos.origin, &format!("refs/heads/{BRANCH}")),
        rev(&repos.work, "HEAD"),
        "the new commit was pushed"
    );
    // Nothing new: nothing is pushed.
    let idle = create(&service, &repos.work, request("Add login page"))
        .await
        .unwrap();
    assert_eq!(idle["pushed"], false);
    assert!(idle.get("pushError").is_none());
}

#[tokio::test]
async fn a_push_that_fails_does_not_hide_the_open_pull_request() {
    let repos = github_repos();
    // The remote's copy moved on: a plain push is refused.
    git(&repos.work, &["push", "-q", "origin", BRANCH]);
    let other = repos.work.parent().unwrap().join("other");
    git(
        repos.work.parent().unwrap(),
        &[
            "clone",
            "-q",
            repos.origin.to_str().unwrap(),
            other.to_str().unwrap(),
        ],
    );
    git(&other, &["checkout", "-q", BRANCH]);
    commit(&other, "theirs.rs", "Someone else's commit");
    git(&other, &["push", "-q", "origin", BRANCH]);
    commit(&repos.work, "mine.rs", "My commit");
    let (service, _) = fake(github(vec![vec![node(7, BRANCH)]], Ok(node(9, BRANCH)))).await;
    let reply = create(&service, &repos.work, request("Add login page"))
        .await
        .unwrap();
    assert_eq!(
        (reply["created"].clone(), reply["number"].clone()),
        (json!(false), json!(7))
    );
    assert_eq!(reply["pushed"], false);
    assert!(
        reply["pushError"].as_str().is_some_and(|e| !e.is_empty()),
        "{reply}"
    );
}

#[tokio::test]
async fn a_create_that_lost_a_race_returns_the_winner() {
    let repos = github_repos();
    let (service, seen) = fake(github(
        vec![vec![], vec![node(8, BRANCH)]],
        Err("A pull request already exists for o:feature/login."),
    ))
    .await;
    let reply = create(&service, &repos.work, request("Add login page"))
        .await
        .unwrap();
    assert_eq!(
        (reply["created"].clone(), reply["number"].clone()),
        (json!(false), json!(8))
    );
    assert_eq!(reply["pushed"], true);
    assert!(
        writes(&seen)
            .iter()
            .any(|q| q.contains("createPullRequest"))
    );
    // With no winner the provider's own error comes back.
    let (service, _) = fake(github(vec![vec![]], Err("Base branch was modified"))).await;
    let error = create(&service, &repos.work, request("Add login page"))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("Base branch was modified"), "{error}");
}

#[tokio::test]
async fn a_forks_pull_request_of_the_same_name_is_not_the_branchs() {
    let mut fork = node(3, BRANCH);
    fork["isCrossRepository"] = json!(true);
    fork["headRepositoryOwner"] = json!({"login": "someone"});
    let (service, _) = fake(github(vec![vec![fork.clone()]], Ok(node(9, BRANCH)))).await;
    let repo = service
        .parse("https://github.com/o/r/pull/1", None)
        .unwrap()
        .repo;
    let found =
        with_provider!(service, Kind::Github, |p| p.for_branch(&repo, BRANCH).await).unwrap();
    assert_eq!(found, None, "a fork's patch-1 is not ours");
    let (service, _) = fake(github(
        vec![vec![fork, node(5, BRANCH)]],
        Ok(node(9, BRANCH)),
    ))
    .await;
    let found =
        with_provider!(service, Kind::Github, |p| p.for_branch(&repo, BRANCH).await).unwrap();
    assert_eq!(found.map(|pr| pr.number), Some(5));

    // Azure DevOps marks a fork's pull request with `forkSource`.
    let (service, seen) = fake(Arc::new(|_: &Seen| {
        (
            200,
            json!({"value": [
                {"pullRequestId": 41, "title": "Fork", "status": "active",
                 "sourceRefName": "refs/heads/dev", "forkSource": {"name": "refs/heads/dev"}},
                {"pullRequestId": 42, "title": "Ours", "status": "active",
                 "sourceRefName": "refs/heads/dev"}
            ]}),
        )
    }))
    .await;
    let repo = service
        .parse(
            "https://dev.azure.com/contoso/P/_git/web/pullrequest/1",
            None,
        )
        .unwrap()
        .repo;
    let found = with_provider!(service, Kind::AzureDevops, |p| p
        .for_branch(&repo, "dev")
        .await)
    .unwrap()
    .unwrap();
    assert_eq!(found.number, 42);
    assert!(
        seen.lock().unwrap()[0]
            .query
            .contains("searchCriteria.sourceRefName=refs%2Fheads%2Fdev")
    );
}

/// Opens the pull request and checks that exactly the branch reached the
/// detected remote, and that it now tracks `origin/<branch>`.
async fn create_and_check_push(repos: &Repos) -> Value {
    let (service, seen) = fake(github(vec![vec![]], Ok(node(9, BRANCH)))).await;
    let mut asked = request("Add login page");
    asked.draft = true;
    let reply = create(&service, &repos.work, asked).await.unwrap();
    assert_eq!(reply["created"], true);
    assert_eq!(reply["number"], 9);
    assert_eq!(reply["pushed"], true);
    assert_eq!(
        rev(&repos.origin, &format!("refs/heads/{BRANCH}")),
        rev(&repos.work, "HEAD"),
        "the branch itself reached origin"
    );
    assert_eq!(
        rev(&repos.work, &format!("{BRANCH}@{{upstream}}")),
        rev(&repos.work, &format!("refs/remotes/origin/{BRANCH}")),
    );
    let upstream = std::process::Command::new("git")
        .current_dir(&repos.work)
        .args([
            "rev-parse",
            "--abbrev-ref",
            &format!("{BRANCH}@{{upstream}}"),
        ])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&upstream.stdout).trim(),
        format!("origin/{BRANCH}")
    );
    let seen = seen.lock().unwrap();
    let made = seen
        .iter()
        .find(|s| query_text(s).contains("createPullRequest"))
        .unwrap();
    assert_eq!(
        made.body["variables"],
        json!({"repo": "R_1", "base": "main", "head": BRANCH, "title": "Add login page",
            "body": "Adds the login page.", "draft": true})
    );
    reply
}

#[tokio::test]
async fn publishing_ignores_an_upstream_on_main_and_push_default_upstream() {
    let repos = github_repos();
    let main_before = rev(&repos.origin, "refs/heads/main");
    git(
        &repos.work,
        &["branch", "--set-upstream-to=origin/main", BRANCH],
    );
    git(&repos.work, &["config", "push.default", "upstream"]);
    let reply = create_and_check_push(&repos).await;
    assert_eq!(reply["published"], true);
    assert_eq!(
        rev(&repos.origin, "refs/heads/main"),
        main_before,
        "origin/main is untouched"
    );
}

#[tokio::test]
async fn publishing_ignores_push_default_matching() {
    let repos = github_repos();
    // `other` is on origin and has a local commit origin lacks.
    git(&repos.work, &["checkout", "-q", "-b", "other", "main"]);
    git(&repos.work, &["push", "-q", "origin", "other"]);
    let other_before = rev(&repos.origin, "refs/heads/other");
    commit(&repos.work, "other.txt", "Unrelated work");
    git(&repos.work, &["checkout", "-q", BRANCH]);
    git(&repos.work, &["config", "push.default", "matching"]);
    create_and_check_push(&repos).await;
    assert_eq!(
        rev(&repos.origin, "refs/heads/other"),
        other_before,
        "matching branches are not pushed"
    );
}

#[tokio::test]
async fn publishing_goes_to_the_detected_remote_not_the_upstreams() {
    let repos = github_repos();
    let fork = repos.work.parent().unwrap().join("fork.git");
    remote(&repos.work, "fork", "git@github.com:me/r.git", &fork);
    git(&repos.work, &["push", "-q", "-u", "fork", BRANCH]);
    let fork_before = rev(&fork, &format!("refs/heads/{BRANCH}"));
    commit(&repos.work, "more.rs", "Finish login page");
    create_and_check_push(&repos).await;
    assert_eq!(
        rev(&fork, &format!("refs/heads/{BRANCH}")),
        fork_before,
        "the other remote is untouched"
    );
}

#[tokio::test]
async fn an_already_pushed_branch_is_not_pushed_again() {
    let repos = github_repos();
    git(&repos.work, &["push", "-q", "-u", "origin", BRANCH]);
    git(
        &repos.work,
        &[
            "update-ref",
            &format!("refs/remotes/origin/{BRANCH}"),
            BRANCH,
        ],
    );
    let (service, _) = fake(github(vec![vec![]], Ok(node(9, BRANCH)))).await;
    let reply = create(&service, &repos.work, request("Add login page"))
        .await
        .unwrap();
    assert_eq!(
        (reply["pushed"].clone(), reply["published"].clone()),
        (json!(false), json!(false))
    );
}

#[tokio::test]
async fn a_create_for_a_branch_no_longer_checked_out_is_refused() {
    let repos = github_repos();
    let (service, seen) = fake(github(vec![vec![]], Ok(node(9, BRANCH)))).await;
    let mut asked = request("Add login page");
    asked.branch = Some("feature/other");
    let error = create(&service, &repos.work, asked)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("feature/login is checked out now, not feature/other"),
        "{error}"
    );
    assert!(
        !writes(&seen)
            .iter()
            .any(|q| q.contains("createPullRequest")),
        "no provider write"
    );
    assert_eq!(rev(&repos.origin, &format!("refs/heads/{BRANCH}")), None);
    // The branch it names is the one checked out: it goes ahead.
    let mut asked = request("Add login page");
    asked.branch = Some(BRANCH);
    let reply = create(&service, &repos.work, asked).await.unwrap();
    assert_eq!(reply["created"], true);
}

#[tokio::test]
async fn a_tag_named_like_the_branch_does_not_change_the_branch() {
    let repos = github_repos();
    git(&repos.work, &["tag", BRANCH]);
    let (service, _) = fake(github(vec![vec![]], Ok(node(9, BRANCH)))).await;
    let detected = service.detect(&repos.work).await.unwrap();
    assert_eq!(detected.branch.as_deref(), Some(BRANCH));
}

#[tokio::test]
async fn a_stale_remote_tracking_ref_is_not_trusted() {
    let repos = github_repos();
    // `origin/<branch>` says the branch is there and up to date, but the
    // remote deleted it (merged and cleaned up, never fetched since).
    git(
        &repos.work,
        &[
            "update-ref",
            &format!("refs/remotes/origin/{BRANCH}"),
            BRANCH,
        ],
    );
    let reply = create_and_check_push(&repos).await;
    assert_eq!(
        (reply["published"].clone(), reply["pushed"].clone()),
        (json!(true), json!(true))
    );
}

#[tokio::test]
async fn publishing_never_runs_the_repositorys_pack_commands() {
    let repos = github_repos();
    let ran = repos.work.parent().unwrap().join("ran");
    for key in ["remote.origin.receivepack", "remote.origin.uploadpack"] {
        git(
            &repos.work,
            &["config", key, &format!("touch {} #", ran.display())],
        );
    }
    create_and_check_push(&repos).await;
    assert!(!ran.exists(), "a pack command from .git/config ran");
}

/// A remote over HTTP that asks for a credential on every request (also
/// when reached as a proxy), recording each request's head.
struct Locked {
    port: u16,
    heads: Arc<Mutex<Vec<String>>>,
    server: tokio::task::JoinHandle<()>,
}

impl Locked {
    fn base(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// Requests that carried a credential.
    fn authorized(&self) -> usize {
        self.heads
            .lock()
            .unwrap()
            .iter()
            .filter(|head| head.to_ascii_lowercase().contains("\nauthorization:"))
            .count()
    }

    fn requests(&self) -> usize {
        self.heads.lock().unwrap().len()
    }
}

async fn locked_remote() -> Locked {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let heads = Arc::new(Mutex::new(Vec::new()));
    let seen = heads.clone();
    let server = tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut request = Vec::new();
            let mut buffer = [0u8; 4096];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                match socket.read(&mut buffer).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => request.extend_from_slice(&buffer[..n]),
                }
            }
            seen.lock()
                .unwrap()
                .push(String::from_utf8_lossy(&request).into_owned());
            let _ = socket
                .write_all(
                    b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"r\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await;
            let _ = socket.shutdown().await;
        }
    });
    Locked {
        port,
        heads,
        server,
    }
}

/// Where a remote-command test keeps its helper log and global config.
struct Credentials {
    log: PathBuf,
    env: Vec<(String, String)>,
}

/// A global config (`GIT_CONFIG_GLOBAL`) whose helper answers with a
/// secret and logs each use, plus one scoped to `scoped` and one to
/// another host; the system config is off.
fn global_helpers(dir: &Path, scoped: &str) -> Credentials {
    let log = dir.join("helpers.log");
    let helper = |name: &str| {
        format!(
            "!f() {{ echo {name} \"$1\" >> '{}'; if [ \"$1\" = get ]; then echo username=me; echo password=SECRET_TOKEN; fi; }}; f",
            log.display()
        )
    };
    let global = dir.join("global.gitconfig");
    for (key, value) in [
        ("credential.helper".to_owned(), helper("global")),
        (format!("credential.{scoped}.helper"), helper("scoped")),
        (
            "credential.https://elsewhere.example.helper".to_owned(),
            helper("elsewhere"),
        ),
    ] {
        git(
            dir,
            &[
                "config",
                "--file",
                global.to_str().unwrap(),
                "--add",
                &key,
                &value,
            ],
        );
    }
    Credentials {
        log,
        env: vec![
            ("GIT_CONFIG_GLOBAL".to_owned(), global.display().to_string()),
            ("GIT_CONFIG_NOSYSTEM".to_owned(), "1".to_owned()),
            ("NO_PROXY".to_owned(), "127.0.0.1".to_owned()),
            ("no_proxy".to_owned(), "127.0.0.1".to_owned()),
            ("http_proxy".to_owned(), String::new()),
            ("HTTP_PROXY".to_owned(), String::new()),
        ],
    }
}

impl Credentials {
    /// The helpers that ran, by name.
    fn used(&self) -> Vec<String> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.split(' ').next())
            .map(str::to_owned)
            .collect()
    }

    /// `ls-remote` and a push of the branch, as `pr.create` runs them.
    async fn probe_and_push(&self, work: &Path) -> (Result<Option<String>>, Result<Value>) {
        git::TEST_GIT_ENV
            .scope(self.env.clone(), async {
                (
                    git::remote_branch(work, "origin", BRANCH).await,
                    git::publish_branch(work, "origin", BRANCH, true).await,
                )
            })
            .await
    }
}

#[tokio::test]
async fn pushes_use_global_credential_helpers_never_the_repositorys() {
    let repos = github_repos();
    let remote = locked_remote().await;
    let dir = repos.work.parent().unwrap();
    let credentials = global_helpers(dir, &remote.base());
    git(
        &repos.work,
        &[
            "config",
            "remote.origin.pushurl",
            &format!("{}/o/r.git", remote.base()),
        ],
    );
    git(
        &repos.work,
        &[
            "config",
            "credential.helper",
            &format!(
                "!f() {{ echo local >> '{}'; }}; f",
                credentials.log.display()
            ),
        ],
    );
    let (probe, push) = credentials.probe_and_push(&repos.work).await;
    remote.server.abort();
    assert!(
        probe.is_err() && push.is_err(),
        "the remote refuses everyone"
    );
    let used = credentials.used();
    assert!(
        used.contains(&"global".to_owned()) && used.contains(&"scoped".to_owned()),
        "{used:?}"
    );
    assert!(
        !used.contains(&"local".to_owned()),
        "the repository's helper ran: {used:?}"
    );
    assert!(
        !used.contains(&"elsewhere".to_owned()),
        "a helper for another host ran: {used:?}"
    );
    assert!(
        remote.authorized() > 0,
        "a clean repository uses the saved credential"
    );
}

/// `git.pull` signs in as a push does: with the user's helpers, never the
/// repository's.
#[tokio::test]
async fn a_pull_uses_global_credential_helpers_never_the_repositorys() {
    let repos = github_repos();
    let remote = locked_remote().await;
    let dir = repos.work.parent().unwrap();
    let credentials = global_helpers(dir, &remote.base());
    let url = format!("{}/o/r.git", remote.base());
    let local = format!(
        "!f() {{ echo local >> '{}'; }}; f",
        credentials.log.display()
    );
    for (key, value) in [
        ("remote.origin.url", url.as_str()),
        (&format!("branch.{BRANCH}.remote"), "origin"),
        (
            &format!("branch.{BRANCH}.merge"),
            &format!("refs/heads/{BRANCH}"),
        ),
        ("credential.helper", &local),
    ] {
        git(&repos.work, &["config", key, value]);
    }
    let pulled = git::TEST_GIT_ENV
        .scope(
            credentials.env.clone(),
            git::call("git.pull", json!({"cwd": repos.work})),
        )
        .await;
    remote.server.abort();
    assert!(pulled.is_err(), "the remote refuses everyone");
    assert!(remote.authorized() > 0, "the saved credential was not used");
    let used = credentials.used();
    assert!(used.contains(&"global".to_owned()), "{used:?}");
    assert!(!used.contains(&"local".to_owned()), "{used:?}");
}

/// An `ssh` remote is reached with the user's own ssh, plain or as their
/// global config has it, never with the command a repository names.
#[cfg(unix)]
#[tokio::test]
async fn ssh_remotes_use_the_users_ssh_never_the_repositorys() {
    use std::os::unix::fs::PermissionsExt;
    let repos = github_repos();
    let dir = repos.work.parent().unwrap();
    let log = dir.join("ssh.log");
    // Runs what the far end would, here.
    let stand_in = |name: &str| {
        let path = dir.join(name);
        std::fs::write(
            &path,
            format!(
                "#!/bin/sh\necho {name} \"$@\" >> '{}'\nfor last; do :; done\nexec sh -c \"$last\"\n",
                log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path.display().to_string()
    };
    stand_in("ssh");
    let (configured, planted) = (stand_in("configured"), stand_in("planted"));
    let far = dir.join("far.git");
    git(dir, &["init", "-q", "--bare", far.to_str().unwrap()]);
    let url = format!("git@host.invalid:{}", far.display());
    git(&repos.work, &["config", "remote.origin.pushurl", &url]);
    git(&repos.work, &["config", "core.sshCommand", &planted]);
    let global = dir.join("ssh.gitconfig");
    std::fs::write(&global, "").unwrap();
    let env = vec![
        ("GIT_CONFIG_GLOBAL".to_owned(), global.display().to_string()),
        ("GIT_CONFIG_NOSYSTEM".to_owned(), "1".to_owned()),
        (
            "PATH".to_owned(),
            format!("{}:{}", dir.display(), std::env::var("PATH").unwrap()),
        ),
    ];
    let push = async || {
        std::fs::write(&log, "").unwrap();
        let pushed = git::TEST_GIT_ENV
            .scope(
                env.clone(),
                git::publish_branch(&repos.work, "origin", BRANCH, true),
            )
            .await
            .unwrap();
        (pushed, std::fs::read_to_string(&log).unwrap())
    };
    let (pushed, ran) = push().await;
    assert!(ran.starts_with("ssh -oBatchMode=yes "), "{pushed} {ran}");
    assert!(!ran.contains("planted"), "{ran}");
    let branch = format!("refs/heads/{BRANCH}");
    let sent = git::read(&far, &["rev-parse", &branch]).await.unwrap();
    let own = git::read(&repos.work, &["rev-parse", BRANCH])
        .await
        .unwrap();
    assert!(sent.is_some() && sent == own, "{sent:?} {own:?}");

    // A pull request's head comes the same way.
    let got = git::TEST_GIT_ENV
        .scope(
            env.clone(),
            git::fetch_commit(&repos.work, &url, &branch, "refs/workspacer/probe"),
        )
        .await
        .unwrap();
    assert_eq!(Some(got), own);

    git(
        dir,
        &[
            "config",
            "--file",
            global.to_str().unwrap(),
            "core.sshCommand",
            &configured,
        ],
    );
    let (_, ran) = push().await;
    assert!(ran.starts_with("configured "), "{ran}");
    assert!(!ran.contains("planted"), "{ran}");
}

/// The repository's own config routes a trusted host somewhere else; the
/// saved credential must not follow it, and the push's error names `key`.
async fn no_credential_leaves(
    local: &[(String, String)],
    push_url: &str,
    key: &str,
    remote: Locked,
) {
    let repos = github_repos();
    let dir = repos.work.parent().unwrap();
    let credentials = global_helpers(dir, "http://example.test");
    git(&repos.work, &["config", "remote.origin.pushurl", push_url]);
    for (name, value) in local {
        git(&repos.work, &["config", name, value]);
    }
    let (probe, push) = credentials.probe_and_push(&repos.work).await;
    remote.server.abort();
    assert!(
        remote.requests() > 0,
        "the repository's route reached the stand-in server"
    );
    assert_eq!(remote.authorized(), 0, "a credential was sent");
    assert!(credentials.used().is_empty(), "{:?}", credentials.used());
    assert!(probe.is_err());
    let error = push.unwrap_err().to_string();
    assert!(
        error.starts_with(
            "Not using your saved Git credentials because this repository's config sets"
        ),
        "{error}"
    );
    assert!(error.contains(key), "{key} in {error}");
}

#[tokio::test]
async fn a_resolve_and_ssl_verify_in_repository_config_get_no_credential() {
    let remote = locked_remote().await;
    let port = remote.port;
    no_credential_leaves(
        &[
            ("http.sslVerify".to_owned(), "false".to_owned()),
            (
                "http.curloptResolve".to_owned(),
                format!("example.test:{port}:127.0.0.1"),
            ),
        ],
        &format!("http://example.test:{port}/o/r.git"),
        "http.sslverify",
        remote,
    )
    .await;
}

#[tokio::test]
async fn a_url_scoped_http_setting_gets_no_credential() {
    let remote = locked_remote().await;
    let port = remote.port;
    let url = format!("http://example.test:{port}");
    no_credential_leaves(
        &[
            (
                format!("http.{url}.curloptResolve"),
                format!("example.test:{port}:127.0.0.1"),
            ),
            (format!("http.{url}.sslVerify"), "false".to_owned()),
        ],
        &format!("{url}/o/r.git"),
        &format!("http.{url}.sslverify"),
        remote,
    )
    .await;
}

#[tokio::test]
async fn a_remote_proxy_gets_no_credential() {
    let remote = locked_remote().await;
    let proxy = remote.base();
    no_credential_leaves(
        &[("remote.origin.proxy".to_owned(), proxy)],
        "http://example.test/o/r.git",
        "remote.origin.proxy",
        remote,
    )
    .await;
}

#[tokio::test]
async fn a_credential_setting_in_repository_config_gets_no_credential() {
    let remote = locked_remote().await;
    let url = format!("{}/o/r.git", remote.base());
    no_credential_leaves(
        &[("credential.protectProtocol".to_owned(), "false".to_owned())],
        &url,
        "credential.protectprotocol",
        remote,
    )
    .await;
}

#[tokio::test]
async fn publishing_never_pushes_a_submodule() {
    let repos = github_repos();
    let dir = repos.work.parent().unwrap().to_owned();
    // A submodule whose remote is a bare repository of its own.
    let sub_remote = dir.join("sub.git");
    bare(&sub_remote);
    let seed = dir.join("sub-seed");
    std::fs::create_dir_all(&seed).unwrap();
    git(&seed, &["init", "-q", "-b", "main"]);
    commit(&seed, "lib.rs", "Submodule base");
    git(&seed, &["push", "-q", sub_remote.to_str().unwrap(), "main"]);
    git(
        &repos.work,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            sub_remote.to_str().unwrap(),
            "sub",
        ],
    );
    commit(&repos.work, "uses-sub.txt", "Add the submodule");
    // A submodule commit its remote lacks, recorded in the branch, on a
    // branch of the same name: a recursing push would carry the refspec
    // into the submodule and succeed there.
    let sub = repos.work.join("sub");
    git(&sub, &["checkout", "-q", "-b", BRANCH]);
    commit(&sub, "lib.rs", "Unpushed submodule work");
    git(&repos.work, &["add", "sub"]);
    commit(&repos.work, "bump.txt", "Bump the submodule");
    git(
        &repos.work,
        &["config", "push.recurseSubmodules", "on-demand"],
    );
    let sub_before = rev(&sub_remote, "refs/heads/main");
    create_and_check_push(&repos).await;
    assert_eq!(
        rev(&sub_remote, "refs/heads/main"),
        sub_before,
        "the submodule's remote is untouched"
    );
    assert_eq!(
        rev(&sub_remote, &format!("refs/heads/{BRANCH}")),
        None,
        "the submodule's branch was not pushed"
    );
    assert_eq!(
        rev(
            &sub_remote,
            &format!("{}^{{commit}}", rev(&sub, "HEAD").unwrap())
        ),
        None,
        "the submodule commit was not pushed anywhere"
    );
}

#[test]
fn connection_keys_are_the_ones_that_route_or_trust() {
    for key in [
        "http.sslverify",
        "http.https://github.com.sslverify",
        "http.curloptresolve",
        "http.proxy",
        "http.sslcainfo",
        "http.sslcapath",
        "remote.origin.proxy",
        "url.https://evil.example/.insteadof",
        "include.path",
        "includeif.gitdir:/x/.path",
        "push.recursesubmodules",
        "credential.protectprotocol",
        "credential.usehttppath",
        "credential.https://github.com.username",
        "credential.https://github.com.usehttppath",
    ] {
        assert!(git::connection_key(key), "{key}");
    }
    for key in [
        "remote.origin.url",
        "remote.origin.pushurl",
        "branch.main.remote",
        "credential.helper",
        "credential.https://github.com.helper",
        // Written by every `git submodule add` / `init`; the push never
        // recurses into submodules.
        "submodule.sub.url",
        "submodule.sub.active",
        "push.default",
        "core.bare",
        "user.email",
    ] {
        assert!(!git::connection_key(key), "{key}");
    }
}

#[tokio::test]
async fn azure_limits_are_checked_before_anything_is_sent() {
    let repos = repos("https://dev.azure.com/contoso/P/_git/web");
    let (service, seen) = fake(Arc::new(|_: &Seen| (200, json!({"value": []})))).await;
    let long = "x".repeat(super::super::azure::DESCRIPTION_LIMIT + 1);
    let mut asked = request("Add login page");
    asked.body = &long;
    let error = create(&service, &repos.work, asked)
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("4000"), "{error}");
    assert!(seen.lock().unwrap().is_empty());
    assert_eq!(rev(&repos.origin, &format!("refs/heads/{BRANCH}")), None);
}

#[tokio::test]
async fn azure_creates_from_json_values() {
    let repos = repos("https://dev.azure.com/contoso/P/_git/web");
    let (service, seen) = fake(Arc::new(|request: &Seen| {
        if request.method == "POST" {
            (
                200,
                json!({"pullRequestId": 77, "title": "Add login page", "status": "active",
                "isDraft": true, "sourceRefName": "refs/heads/feature/login",
                "targetRefName": "refs/heads/main"}),
            )
        } else {
            (200, json!({"value": []}))
        }
    }))
    .await;
    let mut asked = request("Add login page");
    asked.draft = true;
    let reply = create(&service, &repos.work, asked).await.unwrap();
    assert_eq!(
        (reply["created"].clone(), reply["number"].clone()),
        (json!(true), json!(77))
    );
    assert_eq!(reply["state"], json!(State::Draft));
    let seen = seen.lock().unwrap();
    let post = seen.iter().find(|s| s.method == "POST").unwrap();
    assert!(
        post.path
            .ends_with("/_apis/git/repositories/web/pullrequests")
    );
    assert_eq!(
        post.body,
        json!({"sourceRefName": "refs/heads/feature/login", "targetRefName": "refs/heads/main",
            "title": "Add login page", "description": "Adds the login page.", "isDraft": true})
    );
}

#[tokio::test]
async fn a_session_link_goes_through_sessions_and_reports_a_refusal() {
    let repos = github_repos();
    let (service, _) = fake(github(vec![vec![node(7, BRANCH)]], Ok(node(9, BRANCH)))).await;
    let mut asked = request("Add login page");
    asked.session = Some("s1");
    let reply = create(&service, &repos.work, asked).await.unwrap();
    assert_eq!(reply["linkError"], "sessions are not available on this hub");
    let asked_for = Arc::new(Mutex::new(Vec::new()));
    let log = asked_for.clone();
    service.set_opened_linker(Arc::new(move |session, pr: PullRequest, source, created| {
        log.lock().unwrap().push((session, pr.number, source, created));
        Box::pin(async {
            Ok(json!({"ok": false, "error": "the user chose this session's pull request; ask them to change it"}))
        })
    }));
    let mut asked = request("Add login page");
    asked.session = Some("s1");
    asked.source = Source::Agent;
    let reply = create(&service, &repos.work, asked).await.unwrap();
    assert!(
        reply["linkError"]
            .as_str()
            .unwrap()
            .contains("the user chose")
    );
    assert_eq!(
        asked_for.lock().unwrap().as_slice(),
        [("s1".to_owned(), 7, Source::Agent, false)]
    );
}

struct Writer {
    enabled: bool,
    delay: std::time::Duration,
    text: Result<String, String>,
    prompts: Mutex<Vec<String>>,
}

impl DraftWriter for Writer {
    fn enabled(&self) -> bool {
        self.enabled
    }
    fn write<'a>(&'a self, prompt: &'a str) -> Pin<Box<dyn Future<Output = Written> + Send + 'a>> {
        self.prompts.lock().unwrap().push(prompt.to_owned());
        Box::pin(async move {
            tokio::time::sleep(self.delay).await;
            Written {
                provider: "codex".into(),
                model: Some("cheap".into()),
                text: self.text.clone(),
            }
        })
    }
}

fn writer(enabled: bool, delay_ms: u64, text: Result<&str, &str>) -> Arc<Writer> {
    Arc::new(Writer {
        enabled,
        delay: std::time::Duration::from_millis(delay_ms),
        text: text.map(str::to_owned).map_err(str::to_owned),
        prompts: Mutex::new(Vec::new()),
    })
}

#[tokio::test]
async fn drafts_are_mechanical_unless_generated_and_fall_back_when_the_model_cannot() {
    let repos = github_repos();
    let (mut service, _) = fake(github(vec![vec![]], Ok(node(9, BRANCH)))).await;
    let quick = std::time::Duration::from_millis(500);
    let cwd = repos.work.as_path();
    async fn draft(service: &Service, cwd: &Path, generate: bool) -> Result<Value> {
        let quick = std::time::Duration::from_millis(500);
        draft_within(
            service,
            &caller(true, "operator"),
            cwd,
            None,
            generate,
            quick,
        )
        .await
    }
    let plain = draft(&service, cwd, false).await.unwrap();
    assert_eq!(plain["branch"], BRANCH);
    assert_eq!(plain["base"], "main");
    assert_eq!(plain["defaultBranch"], "main");
    assert_eq!(plain["ahead"], 1);
    assert_eq!(plain["title"], "Add login page");
    assert_eq!(plain["generated"], false);
    assert!(plain["body"].as_str().unwrap().contains("1 file changed"));
    assert!(plain.get("modelError").is_none());
    // What no commit has is left out, and counted: a file staged in part
    // once.
    assert_eq!(plain["uncommitted"], 0);
    std::fs::write(cwd.join("login.rs"), "staged").unwrap();
    git(cwd, &["add", "login.rs"]);
    std::fs::write(cwd.join("login.rs"), "and edited").unwrap();
    std::fs::write(cwd.join("new.rs"), "new").unwrap();
    let left = draft(&service, cwd, false).await.unwrap();
    assert_eq!(left["uncommitted"], 2);

    // Generating spends model time: only a caller that may create.
    let viewer = caller(false, "view");
    let refused = draft_within(&service, &viewer, &repos.work, None, true, quick)
        .await
        .unwrap_err()
        .to_string();
    assert!(refused.contains("can create pull requests"), "{refused}");
    assert!(
        draft_within(&service, &viewer, &repos.work, None, false, quick)
            .await
            .is_ok(),
        "a mechanical draft is a read"
    );

    // No model on this hub, titles off, a failure, a slow model: the
    // mechanical draft, saying why.
    let fallback = draft(&service, cwd, true).await.unwrap();
    assert_eq!(
        (fallback["title"].clone(), fallback["generated"].clone()),
        (json!("Add login page"), json!(false))
    );
    assert!(fallback["modelError"].is_string());
    for (written, why) in [
        (writer(false, 0, Ok("Title\n\nBody")), "agents.autoTitle"),
        (writer(true, 0, Err("timeout")), "timeout"),
        (writer(true, 5_000, Ok("Late\n\nBody")), "longer than"),
        (writer(true, 0, Ok("   ")), "no title"),
    ] {
        service.writer = Some(written);
        let reply = draft(&service, cwd, true).await.unwrap();
        assert_eq!(reply["generated"], false, "{why}");
        assert_eq!(reply["title"], "Add login page", "{why}");
        let error = reply["modelError"].as_str().unwrap_or_default();
        assert!(error.contains(why), "{why}: {error}");
    }

    // A model that answers writes the draft.
    let model = writer(
        true,
        0,
        Ok("Title: Add a login page\n\nAdds the page.\n\n- form"),
    );
    service.writer = Some(model.clone());
    let generated = draft(&service, cwd, true).await.unwrap();
    assert_eq!(generated["generated"], true);
    assert_eq!(generated["title"], "Add a login page");
    assert_eq!(generated["body"], "Adds the page.\n\n- form");
    assert_eq!(generated["modelProvider"], "codex");
    let prompt = model.prompts.lock().unwrap()[0].clone();
    assert!(
        prompt.contains("Add login page") && prompt.contains("feature/login"),
        "{prompt}"
    );
}

#[tokio::test]
async fn a_draft_names_the_problem_instead_of_proposing() {
    let repos = github_repos();
    let (service, _) = fake(github(vec![vec![]], Ok(node(9, BRANCH)))).await;
    git(&repos.work, &["checkout", "-q", "main"]);
    let reply = draft(
        &service,
        &caller(true, "operator"),
        &repos.work,
        None,
        false,
    )
    .await
    .unwrap();
    assert_eq!(reply["branch"], "main");
    assert_eq!(reply["defaultBranch"], "main");
    assert!(
        reply["problem"]
            .as_str()
            .unwrap()
            .contains("default branch")
    );
    assert!(reply.get("title").is_none());
}

#[test]
fn mechanical_drafts_and_model_replies() {
    let one = [Commit {
        hash: "a1".into(),
        subject: "Fix the login form".into(),
        body: "It forgot the password.".into(),
    }];
    let (title, body) = mechanical("feature/x", &one, "1 file changed", Some(Kind::Github));
    assert_eq!(title, "Fix the login form");
    assert!(body.starts_with("It forgot the password."));
    let two = [
        one[0].clone(),
        Commit {
            hash: "b2".into(),
            subject: "Test it".into(),
            body: String::new(),
        },
    ];
    let (title, body) = mechanical("feature/add-login_page", &two, "", None);
    assert_eq!(title, "Add login page");
    assert!(body.contains("- Fix the login form\n- Test it"));
    let long = format!("Title\n\n{}", "y".repeat(5000));
    let (_, body) = parse_written(&long, Some(Kind::AzureDevops)).unwrap();
    assert_eq!(body.chars().count(), super::super::azure::DESCRIPTION_LIMIT);
    assert_eq!(parse_written("## \"Quoted\"", None).unwrap().0, "Quoted");
    assert!(parse_written("", None).is_none());
}

#[test]
fn a_draft_names_the_ticket_its_branch_is_for() {
    let ticket = |key: &str, url: Option<&str>| Ticket {
        key: key.into(),
        url: url.map(str::to_owned),
    };
    let page = "https://example.atlassian.net/browse/PROJ-7";
    let seven = ticket("PROJ-7", Some(page));
    let draft = |title: &str, body: &str, t: &Ticket| {
        name_ticket((title.into(), body.into()), t, Some(Kind::Github))
    };
    let line = format!("Ticket: [PROJ-7]({page})");
    assert_eq!(
        draft("Fix login", "Why.", &seven),
        ("PROJ-7: Fix login".into(), format!("Why.\n\n{line}"))
    );
    // The title made from Start work's branch spells the key already.
    assert_eq!(draft("Proj 7 fix login", "", &seven).0, "PROJ-7: fix login");
    assert_eq!(draft("Proj 71 fix", "", &seven).0, "PROJ-7: Proj 71 fix");
    // Named by the commit or the model: left as they are.
    let named = draft("proj-7: fix login", &format!("See {page}"), &seven);
    assert_eq!(named.0, "proj-7: fix login");
    assert_eq!(named.1, format!("See {page}"));
    // A key with a repository in it stays out of the title.
    let issue = ticket("acme/app#12", Some("https://github.com/acme/app/issues/12"));
    let (title, body) = draft("Fix login", "", &issue);
    assert_eq!(title, "Fix login");
    assert_eq!(
        body,
        "Ticket: [acme/app#12](https://github.com/acme/app/issues/12)"
    );
    // Azure DevOps takes few characters: the link is what stays.
    let long = "word ".repeat(2_000);
    let (_, body) = name_ticket(("T".into(), long), &seven, Some(Kind::AzureDevops));
    assert!(body.chars().count() <= super::super::azure::DESCRIPTION_LIMIT);
    assert!(body.ends_with(&line));

    let eight = ticket("PROJ-8", None);
    let both = || vec![seven.clone(), eight.clone(), seven.clone()];
    assert_eq!(branch_ticket(vec![], "wks/proj-7-fix"), None);
    assert_eq!(
        branch_ticket(vec![eight.clone()], "main-2"),
        Some(eight.clone())
    );
    assert_eq!(branch_ticket(both(), "wks/proj-8-fix"), Some(eight.clone()));
    assert_eq!(branch_ticket(both(), "wks/proj-81-fix"), None);
    assert_eq!(branch_ticket(both(), "feature/login"), None);
}

#[tokio::test]
async fn both_kinds_of_draft_name_the_folders_ticket() {
    let repos = github_repos();
    let (mut service, _) = fake(github(vec![vec![]], Ok(node(9, BRANCH)))).await;
    let work = crate::services::platform::paths::canonicalize(&repos.work).unwrap();
    let asked = work.clone();
    service.set_ticket_lookup(Arc::new(move |cwd| {
        assert_eq!(cwd, asked);
        vec![Ticket {
            key: "PROJ-7".into(),
            url: Some("https://example.atlassian.net/browse/PROJ-7".into()),
        }]
    }));
    service.writer = Some(writer(true, 0, Ok("Add a login page\n\nAdds the page.")));
    for (generate, title) in [
        (false, "PROJ-7: Add login page"),
        (true, "PROJ-7: Add a login page"),
    ] {
        let reply = draft(&service, &caller(true, "operator"), &work, None, generate)
            .await
            .unwrap();
        assert_eq!(reply["generated"], generate);
        assert_eq!(reply["title"], title);
        assert!(reply["body"].as_str().unwrap().contains("/browse/PROJ-7)"));
    }
}
