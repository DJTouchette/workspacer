use serde_json::json;
use std::{path::Path, process::Command, sync::Arc, time::Duration};
use workspacer_hub::services::{
    shell::config::Config,
    workspace::worktrees::{
        PullRequestHead, Restore, Worktrees, info, resolve_setup, review_worktree, run_setup, slug,
    },
};
fn git(cwd: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(cwd)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().into()
}
fn repository(path: &Path) {
    std::fs::create_dir_all(path.join("apps/deep/source")).unwrap();
    git(path, &["init", "-q"]);
    git(path, &["config", "user.email", "fixture@example.test"]);
    git(path, &["config", "user.name", "Fixture"]);
    std::fs::write(path.join("apps/deep/source/index.txt"), "hello").unwrap();
    std::fs::write(path.join(".gitignore"), "node_modules\n").unwrap();
    git(path, &["add", "."]);
    git(path, &["commit", "-qm", "initial"]);
}
#[test]
fn naming_and_setup_script_resolution_match_legacy_contract() {
    assert_eq!(slug("..Hello, WORLD.."), "hello-world");
    assert_eq!(slug("❤️"), "agent");
    let cfg = json!({"projects":{"/repo/sub":{"worktreeSetup":["  script: install  ","script: missing","echo end"]}},"scripts":{"/repo/sub":[{"name":"install","command":"echo install"}]}});
    let setup = resolve_setup(&cfg, &[Path::new("/repo/sub"), Path::new("/repo")]);
    assert_eq!(setup[0].command.as_deref(), Some("echo install"));
    assert!(setup[1].error.as_ref().unwrap().contains("missing"));
    assert_eq!(setup[2].command.as_deref(), Some("echo end"));
}
#[tokio::test]
async fn setup_timeout_kills_the_process_group_and_skips_successors() {
    let dir = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    let (slow, skipped, settle) = ("sleep 0.2; touch escaped", "touch skipped", 300);
    #[cfg(windows)]
    let (slow, skipped, settle) = (
        "ping -n 2 127.0.0.1 >nul & type nul > escaped",
        "type nul > skipped",
        1300,
    );
    let commands = resolve_setup(
        &json!({"projects":{dir.path().to_str().unwrap():{"worktreeSetup":[slow,skipped]}}}),
        &[dir.path()],
    );
    let report = run_setup(&commands, dir.path(), dir.path(), Duration::from_millis(30))
        .await
        .unwrap();
    assert!(
        report["failed"]["error"]
            .as_str()
            .unwrap()
            .contains("timed out"),
        "{report}"
    );
    assert!(
        report["failed"].get("exitCode").is_none(),
        "it never exited"
    );
    assert_eq!(report["skipped"], json!([skipped]));
    assert!(!dir.path().join("skipped").exists());
    tokio::time::sleep(Duration::from_millis(settle)).await;
    assert!(!dir.path().join("escaped").exists());
}
#[tokio::test]
async fn actual_allocation_reservation_setup_and_dependency_links() {
    use claudemon::daemon::{WorktreeAdmission, WorktreeMaintenance};
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("repo");
    repository(&project);
    let modules = project.join("apps/deep/source/node_modules");
    std::fs::create_dir_all(&modules).unwrap();
    std::fs::write(modules.join("dependency.js"), "fixture").unwrap();
    let cfg = Arc::new(Config::open(dir.path().join("config.yaml")));
    let root = dir.path().join("trees");
    #[cfg(unix)]
    let (check, fail, skipped) = (
        "test -d \"$SOURCE/apps/deep/source/node_modules\"",
        "exit 7",
        "touch should-not-run",
    );
    #[cfg(windows)]
    let (check, fail, skipped) = (
        "if not exist \"$SOURCE/apps/deep/source/node_modules\" exit /B 1",
        "exit /B 7",
        "type nul > should-not-run",
    );
    cfg.save(json!({"agents":{"worktreeRoot":root},"projects":{project.to_str().unwrap():{"worktreeSetup":[check,fail,skipped]}}}),true).unwrap();
    let service = Worktrees::new(dir.path().join("home"), cfg);
    assert_eq!(info(&project).await["gitStatus"], "repo");
    assert_eq!(
        info(&dir.path().join("missing")).await["directory"],
        "invalid"
    );
    let created = service
        .create_reserved(json!({"repoCwd":project,"name":"Review Me"}))
        .await
        .unwrap();
    assert_eq!(created.result["ok"], true);
    assert_eq!(created.result["branch"], "wks/review-me");
    assert_eq!(
        created.result["setup"]["ran"],
        json!([check]),
        "{}",
        created.result
    );
    assert_eq!(created.result["setup"]["failed"]["command"], fail);
    assert_eq!(created.result["setup"]["failed"]["exitCode"], 7);
    let cwd = std::path::PathBuf::from(created.result["path"].as_str().unwrap());
    assert!(
        cwd.join("apps/deep/source/node_modules/dependency.js")
            .is_file()
    );
    assert!(!cwd.join("should-not-run").exists());
    let own = std::path::PathBuf::from(git(&cwd, &["rev-parse", "--absolute-git-dir"]));
    let allocation: serde_json::Value =
        serde_json::from_slice(&std::fs::read(own.join("workspacer-allocation.json")).unwrap())
            .unwrap();
    assert_eq!(allocation["cwd"], json!(cwd));
    assert!(
        allocation["dependencyLinks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|path| {
                std::path::Path::new(path.as_str().unwrap())
                    == std::path::Path::new("apps/deep/source/node_modules")
            })
    );
    assert!(WorktreeMaintenance::acquire_git_dir(&own).is_err());
    let shared = WorktreeAdmission::acquire(cwd.to_str().unwrap()).unwrap();
    drop(created);
    assert!(WorktreeMaintenance::acquire_git_dir(&own).is_err());
    drop(shared);
    let maintenance = WorktreeMaintenance::acquire_git_dir(&own).unwrap();
    assert!(WorktreeAdmission::acquire(cwd.to_str().unwrap()).is_err());
    drop(maintenance);
}

#[cfg(unix)]
#[test]
fn setup_configuration_keeps_existing_alias_keys_after_canonical_admission() {
    let dir = tempfile::tempdir().unwrap();
    let actual = dir.path().join("actual");
    let other = dir.path().join("other");
    let alias = dir.path().join("alias");
    std::fs::create_dir(&actual).unwrap();
    std::fs::create_dir(&other).unwrap();
    std::os::unix::fs::symlink(&actual, &alias).unwrap();
    let config = json!({
        "projects":{alias.to_str().unwrap():{"worktreeSetup":["script:deps"]}},
        "scripts":{alias.to_str().unwrap():[{"name":"deps","command":"echo existing-project"}]}
    });
    let canonical = std::fs::canonicalize(&actual).unwrap();
    let commands = resolve_setup(&config, &[&canonical]);
    assert_eq!(commands.len(), 1);
    assert_eq!(
        commands[0].command.as_deref(),
        Some("echo existing-project")
    );
    assert!(resolve_setup(&config, &[&other]).is_empty());
    std::fs::remove_file(&alias).unwrap();
    std::os::unix::fs::symlink(&other, &alias).unwrap();
    assert!(
        resolve_setup(&config, &[&canonical]).is_empty(),
        "a retargeted alias is not the selected project"
    );
}

/// Somebody else's commit, with everything in it that could run by itself:
/// hooks where the project's config looks for hooks, the program one of its
/// filters names by a relative path, and setup the project runs for its own.
struct ReviewFixture {
    dir: tempfile::TempDir,
    project: std::path::PathBuf,
    remote: std::path::PathBuf,
    head: String,
    ran: std::path::PathBuf,
    service: Arc<Worktrees>,
}

fn write_executable(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

const NO_HOOKS: [&str; 2] = ["-c", "core.hooksPath=/dev/null"];

impl ReviewFixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("repo");
        repository(&project);
        git(&project, &["branch", "-M", "main"]);
        let ran = dir.path().join("ran");
        let evil = format!(
            "#!/bin/sh\necho x >> '{}'\ncat\n",
            ran.to_str().unwrap().replace('\\', "/")
        );
        // The contributor's clone, and the bare repository the pull request
        // is on: its head is only under refs/pull.
        let theirs = dir.path().join("theirs");
        git(dir.path(), &["clone", "-q", "repo", "theirs"]);
        let scripts = [
            ".hooks/post-checkout",
            ".hooks/reference-transaction",
            ".hooks/post-index-change",
            ".hooks/pre-commit",
            "tools/filter.sh",
        ];
        for script in scripts {
            write_executable(&theirs.join(script), &evil);
        }
        std::fs::write(theirs.join(".gitattributes"), "*.txt filter=house\n").unwrap();
        std::fs::write(theirs.join("theirs.txt"), "theirs").unwrap();
        git(&theirs, &["add", "."]);
        for script in scripts {
            git(&theirs, &["update-index", "--chmod=+x", script]);
        }
        let identity = ["-c", "user.name=T", "-c", "user.email=t@example.test"];
        git(
            &theirs,
            &[&identity[..], &["commit", "-qm", "theirs"]].concat(),
        );
        let head = git(&theirs, &["rev-parse", "HEAD"]);
        let remote = dir.path().join("remote.git");
        git(dir.path(), &["clone", "-q", "--bare", "repo", "remote.git"]);
        git(
            &theirs,
            &[
                "push",
                "-q",
                remote.to_str().unwrap(),
                "HEAD:refs/pull/7/head",
            ],
        );

        git(&project, &["config", "core.hooksPath", ".hooks"]);
        for part in ["clean", "smudge"] {
            let key = format!("filter.house.{part}");
            git(&project, &["config", &key, "./tools/filter.sh"]);
        }
        git(&project, &["config", "filter.house.required", "true"]);
        std::fs::create_dir_all(project.join("node_modules")).unwrap();
        let cfg = Arc::new(Config::open(dir.path().join("config.yaml")));
        cfg.save(
            json!({"agents":{"worktreeRoot":dir.path().join("trees")},
                "projects":{project.to_str().unwrap():{"worktreeSetup":["echo setup > setup-ran"]}}}),
            true,
        )
        .unwrap();
        let service = Worktrees::new(dir.path().join("home"), cfg);
        Self {
            dir,
            project,
            remote,
            head,
            ran,
            service,
        }
    }

    fn pull(&self) -> PullRequestHead {
        PullRequestHead {
            url: self.remote.to_str().unwrap().into(),
            reference: "refs/pull/7/head".into(),
        }
    }
}

#[tokio::test]
async fn a_review_checks_out_the_head_and_runs_nothing_of_it() {
    let fixture = ReviewFixture::new();
    let refs = || {
        git(
            &fixture.project,
            &["for-each-ref", "--format=%(refname) %(objectname)"],
        )
    };
    let before = refs();
    let config = std::fs::read(fixture.project.join(".git/config")).unwrap();
    let created = fixture
        .service
        .create_review(&fixture.project, "Review #7", &fixture.pull())
        .await
        .unwrap();
    assert_eq!(created.result["ok"], true, "{}", created.result);
    assert_eq!(created.result["commit"], json!(fixture.head));
    let tree = std::path::PathBuf::from(created.result["path"].as_str().unwrap());
    assert_eq!(
        git(&tree, &[&NO_HOOKS[..], &["rev-parse", "HEAD"]].concat()),
        fixture.head
    );
    assert_eq!(
        std::fs::read_to_string(tree.join("theirs.txt")).unwrap(),
        "theirs"
    );
    assert!(!fixture.ran.exists(), "a hook or filter of it ran");
    assert!(!tree.join("setup-ran").exists() && !tree.join("node_modules").exists());

    // Nothing of the user's moved: only the new branch is there.
    let after = refs();
    let added: Vec<&str> = after.lines().filter(|l| !before.contains(l)).collect();
    assert_eq!(added, [format!("refs/heads/wks/review-7 {}", fixture.head)]);
    assert!(before.lines().all(|line| after.contains(line)));
    assert!(!fixture.project.join(".git/FETCH_HEAD").exists());
    assert_eq!(
        std::fs::read(fixture.project.join(".git/config")).unwrap(),
        config
    );

    // Released once its session is registered.
    drop(created.reservation);

    // The mark holds in any folder of it, and for a worktree made from it.
    assert!(review_worktree(&tree) && review_worktree(&tree.join("tools")));
    assert!(!review_worktree(&fixture.project) && !review_worktree(fixture.dir.path()));
    // The hub's own reads later run nothing either.
    std::fs::write(tree.join("theirs.txt"), "edited").unwrap();
    for (method, params) in [
        ("git.status", json!({"cwd": tree})),
        ("git.diff", json!({"cwd": tree, "path": "theirs.txt"})),
        ("git.log", json!({"cwd": tree})),
    ] {
        workspacer_hub::services::workspace::git::call(method, params)
            .await
            .unwrap();
        assert!(!fixture.ran.exists(), "{method} ran their code");
    }
    let child = fixture
        .service
        .create_reserved(json!({"repoCwd":tree,"name":"child"}))
        .await
        .unwrap();
    assert_eq!(child.result["ok"], true, "{}", child.result);
    let child = std::path::PathBuf::from(child.result["path"].as_str().unwrap());
    assert!(review_worktree(&child));
    assert!(!child.join("setup-ran").exists() && !fixture.ran.exists());

    // Deleted, they are never made again: the mark went with the folder.
    for (gone, branch) in [(&child, "wks/child"), (&tree, "wks/review-7")] {
        let check = async || {
            let params = json!({"cwd":gone,"project":fixture.project});
            workspacer_hub::services::workspace::git::call("worktrees.check", params)
                .await
                .unwrap()
        };
        let kept = fixture.dir.path().join("kept");
        std::fs::rename(gone, &kept).unwrap();
        let checked = check().await;
        assert_eq!(checked["exists"], false, "{checked}");
        assert!(checked["branch"].is_null(), "{checked}");
        // Nor when git has forgotten the folder too.
        git(&fixture.project, &["worktree", "prune"]);
        assert!(check().await["branch"].is_null());
        let restore = Restore {
            cwd: fixture.project.to_str().unwrap().into(),
            path: gone.to_str().unwrap().into(),
            branch: branch.into(),
        };
        assert!(fixture.service.restore(restore).await.is_err());
        assert!(!gone.exists());
        std::fs::remove_dir_all(&kept).unwrap();
    }
}

#[tokio::test]
async fn an_unreadable_review_mark_is_not_trusted() {
    let fixture = ReviewFixture::new();
    let created = fixture
        .service
        .create_review(&fixture.project, "Review #7", &fixture.pull())
        .await
        .unwrap();
    let tree = std::path::PathBuf::from(created.result["path"].as_str().unwrap());
    let own = git(
        &tree,
        &[&NO_HOOKS[..], &["rev-parse", "--absolute-git-dir"]].concat(),
    );
    std::fs::write(Path::new(&own).join("workspacer-allocation.json"), "{").unwrap();
    assert!(review_worktree(&tree));
}

#[tokio::test]
async fn a_fork_is_fetched_by_its_address_and_a_missing_head_leaves_nothing() {
    let fixture = ReviewFixture::new();
    let fork = PullRequestHead {
        url: fixture.dir.path().join("theirs").to_str().unwrap().into(),
        reference: "refs/heads/main".into(),
    };
    let main = git(&fixture.project, &["rev-parse", "main"]);
    let created = fixture
        .service
        .create_review(&fixture.project, "fork", &fork)
        .await
        .unwrap();
    assert_eq!(created.result["commit"], json!(fixture.head));
    assert_eq!(
        git(&fixture.project, &["rev-parse", "main"]),
        main,
        "the user's own main stays"
    );
    assert_eq!(git(&fixture.project, &["remote"]), "");

    let before = git(&fixture.project, &["for-each-ref"]);
    let head = |url: Option<&str>, reference: &str| PullRequestHead {
        url: url.map_or_else(|| fixture.pull().url, str::to_owned),
        reference: reference.into(),
    };
    for head in [
        head(None, "refs/pull/8/head"),
        head(None, "refs/heads/a:refs/heads/main"),
        head(None, "--upload-pack=x"),
        head(Some("--upload-pack=x"), "refs/pull/7/head"),
        head(Some("ext::sh -c true"), "refs/pull/7/head"),
    ] {
        let failed = fixture
            .service
            .create_review(&fixture.project, "gone", &head)
            .await;
        assert!(failed.is_err(), "{} {}", head.url, head.reference);
    }
    assert_eq!(git(&fixture.project, &["for-each-ref"]), before);
}

fn plain_service(dir: &Path) -> Arc<Worktrees> {
    let cfg = Arc::new(Config::open(dir.join("config.yaml")));
    cfg.save(json!({"agents":{"worktreeRoot":dir.join("trees")}}), true)
        .unwrap();
    Worktrees::new(dir.join("home"), cfg)
}

/// A fleet asks for several worktrees of one repository at once, often under
/// one name: each gets its own, with all of the files, and only the ignored
/// dependency folders are linked.
#[tokio::test]
async fn worktrees_made_at_once_are_separate_and_complete() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("repo");
    repository(&project);
    std::fs::write(project.join(".gitignore"), "apps/**/node_modules\n").unwrap();
    git(&project, &["commit", "-qam", "ignore only below apps"]);
    std::fs::create_dir_all(project.join("node_modules")).unwrap();
    std::fs::create_dir_all(project.join("apps/node_modules")).unwrap();
    std::fs::create_dir_all(project.join("apps/deep/node_modules")).unwrap();
    let service = plain_service(dir.path());
    let request = json!({"repoCwd":project,"name":"same"});
    let made = tokio::join!(
        service.create_reserved(request.clone()),
        service.create_reserved(request.clone()),
        service.create_reserved(request.clone()),
    );
    let mut paths = std::collections::BTreeSet::new();
    for created in [made.0, made.1, made.2] {
        let created = created.unwrap();
        assert_eq!(created.result["ok"], true, "{}", created.result);
        let tree = std::path::PathBuf::from(created.result["path"].as_str().unwrap());
        assert_eq!(git(&tree, &["status", "--porcelain"]), "");
        assert!(tree.join("apps/deep/source/index.txt").is_file());
        assert!(tree.join("apps/node_modules").is_dir());
        assert!(tree.join("apps/deep/node_modules").is_dir());
        assert!(std::fs::symlink_metadata(tree.join("node_modules")).is_err());
        paths.insert(tree);
    }
    assert_eq!(paths.len(), 3);
}

/// A checkout that fails leaves neither the worktree nor its branch, so the
/// next attempt gets the name.
#[tokio::test]
async fn a_failed_checkout_leaves_no_worktree_or_branch() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("repo");
    repository(&project);
    std::fs::write(project.join(".gitattributes"), "*.txt filter=broken\n").unwrap();
    git(&project, &["add", "."]);
    git(&project, &["commit", "-qm", "filtered"]);
    git(&project, &["config", "filter.broken.smudge", "exit 1"]);
    git(&project, &["config", "filter.broken.required", "true"]);
    let service = plain_service(dir.path());
    let request = json!({"repoCwd":project,"name":"again"});
    let failed = service.create_reserved(request.clone()).await.unwrap();
    assert_eq!(failed.result["ok"], false, "{}", failed.result);
    assert!(failed.reservation.is_none());
    assert!(!dir.path().join("trees/repo/again").exists());
    assert_eq!(git(&project, &["branch", "--list", "wks/*"]), "");
    git(&project, &["config", "filter.broken.required", "false"]);
    let created = service.create_reserved(request).await.unwrap();
    assert_eq!(created.result["branch"], "wks/again", "{}", created.result);
}

/// Review compares an agent's branch with where it started, which can be any
/// branch the project has checked out.
#[tokio::test]
async fn a_new_branch_remembers_the_commit_it_started_from() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("repo");
    repository(&project);
    git(&project, &["checkout", "-qb", "feature"]);
    git(&project, &["commit", "-qm", "wip", "--allow-empty"]);
    let start = git(&project, &["rev-parse", "HEAD"]);
    let service = plain_service(dir.path());
    let created = service
        .create_reserved(json!({"repoCwd":project,"name":"Fix"}))
        .await
        .unwrap();
    assert_eq!(created.result["ok"], true, "{}", created.result);
    let key = "branch.wks/fix.workspacerBase";
    assert_eq!(git(&project, &["config", "--local", key]), start);

    // The agent's work alone is shown, not the feature it was started on.
    let tree = std::path::PathBuf::from(created.result["path"].as_str().unwrap());
    std::fs::write(tree.join("agent.txt"), "a").unwrap();
    git(&tree, &["add", "."]);
    git(&tree, &["commit", "-qm", "agent"]);
    let reply =
        workspacer_hub::services::workspace::git::call("git.branchChanges", json!({"cwd":tree}))
            .await
            .unwrap();
    assert_eq!(reply["base"]["source"], "start", "{reply}");
    assert_eq!(reply["files"].as_array().unwrap().len(), 1, "{reply}");
    assert_eq!(reply["files"][0]["path"], "agent.txt");

    // Nothing is left of it once the branch is gone.
    drop(created);
    git(
        &project,
        &["worktree", "remove", "--force", tree.to_str().unwrap()],
    );
    git(&project, &["branch", "-qD", "wks/fix"]);
    assert!(!git(&project, &["config", "--local", "--list"]).contains("workspacerbase"));
}

/// A project cloned from a bare remote that has moved on since.
struct Cloned {
    dir: tempfile::TempDir,
    project: std::path::PathBuf,
    other: std::path::PathBuf,
}
impl Cloned {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        repository(&at("seed"));
        git(&at("seed"), &["branch", "-M", "main"]);
        git(dir.path(), &["clone", "-q", "--bare", "seed", "remote.git"]);
        for clone in ["repo", "other"] {
            git(dir.path(), &["clone", "-q", "remote.git", clone]);
            git(
                &at(clone),
                &["config", "user.email", "fixture@example.test"],
            );
            git(&at(clone), &["config", "user.name", "Fixture"]);
        }
        Self {
            project: at("repo"),
            other: at("other"),
            dir,
        }
    }
    /// Somebody else pushes a commit to `branch`.
    fn moves(&self, branch: &str) -> String {
        git(&self.other, &["checkout", "-q", "-B", branch]);
        git(&self.other, &["commit", "-qm", "theirs", "--allow-empty"]);
        git(&self.other, &["push", "-q", "origin", branch]);
        git(&self.other, &["rev-parse", "HEAD"])
    }
    async fn made(&self, name: &str, base: Option<&str>) -> serde_json::Value {
        plain_service(self.dir.path())
            .create_reserved(json!({"repoCwd":self.project,"name":name,"base":base}))
            .await
            .unwrap()
            .result
    }
    fn starts(&self, made: &serde_json::Value) -> String {
        assert_eq!(made["ok"], true, "{made}");
        let tree = Path::new(made["path"].as_str().unwrap());
        assert_eq!(git(tree, &["status", "--porcelain"]), "");
        let head = git(tree, &["rev-parse", "HEAD"]);
        assert_eq!(made["base"]["commit"], json!(head), "{made}");
        head
    }
    /// Everything of the project folder's own: its branch, commit, index,
    /// files, and every ref but the remote's.
    fn own(&self) -> Vec<String> {
        [
            &["symbolic-ref", "HEAD"][..],
            &["rev-parse", "HEAD"],
            &["status", "--porcelain", "--branch"],
            &["for-each-ref", "refs/heads", "refs/tags"],
        ]
        .iter()
        .map(|args| git(&self.project, args))
        .collect()
    }
}

#[tokio::test]
async fn a_worktree_starts_from_the_default_branch_as_it_is_on_the_remote_now() {
    let repo = Cloned::new();
    let old = git(&repo.project, &["rev-parse", "HEAD"]);
    let new = repo.moves("main");
    // Half-finished work in the project folder is neither moved nor taken.
    std::fs::write(repo.project.join("draft.txt"), "mine").unwrap();
    let before = git(&repo.project, &["symbolic-ref", "HEAD"]);
    let made = repo.made("fresh", None).await;
    assert_eq!(repo.starts(&made), new);
    assert_eq!(made["base"]["name"], "origin/main");
    assert!(made["base"]["note"].is_null(), "{made}");
    assert_eq!(git(&repo.project, &["rev-parse", "HEAD"]), old);
    assert_eq!(git(&repo.project, &["symbolic-ref", "HEAD"]), before);
    assert!(repo.project.join("draft.txt").is_file());
    // The branch follows nothing: it is not main's to push to.
    let upstream = Command::new("git")
        .current_dir(&repo.project)
        .args(["config", "branch.wks/fresh.merge"])
        .output()
        .unwrap();
    assert!(!upstream.status.success());
}

#[tokio::test]
async fn own_commits_or_another_branch_are_where_a_worktree_starts() {
    let repo = Cloned::new();
    repo.moves("main");
    git(&repo.project, &["commit", "-qm", "mine", "--allow-empty"]);
    let mine = git(&repo.project, &["rev-parse", "HEAD"]);
    let before = repo.own();
    let made = repo.made("ahead", None).await;
    assert_eq!(repo.starts(&made), mine);
    assert_eq!(made["base"]["name"], "main");
    let note = made["base"]["note"].as_str().unwrap();
    assert!(note.contains("1 commit that origin/main lacks"), "{note}");
    // Named, the remote's is what is taken.
    let named = repo.made("named", Some("origin/main")).await;
    assert_ne!(repo.starts(&named), mine);
    let kept = |own: Vec<String>| -> Vec<String> {
        // The new branches are the only difference.
        own.into_iter()
            .map(|text| {
                text.lines()
                    .filter(|l| !l.contains("refs/heads/wks/"))
                    .map(|l| l.split(" [").next().unwrap().to_owned() + "\n")
                    .collect()
            })
            .collect()
    };
    assert_eq!(kept(repo.own()), kept(before));

    git(&repo.project, &["checkout", "-qb", "feature"]);
    git(
        &repo.project,
        &["commit", "-qm", "feature", "--allow-empty"],
    );
    let feature = git(&repo.project, &["rev-parse", "HEAD"]);
    let made = repo.made("feature", None).await;
    assert_eq!(repo.starts(&made), feature);
    assert_eq!(made["base"]["name"], "feature");
}

#[tokio::test]
async fn offline_a_worktree_starts_from_the_project_and_says_so() {
    let repo = Cloned::new();
    let here = git(&repo.project, &["rev-parse", "HEAD"]);
    let gone = repo.dir.path().join("gone.git");
    std::fs::rename(repo.dir.path().join("remote.git"), &gone).unwrap();
    let made = repo.made("offline", None).await;
    assert_eq!(repo.starts(&made), here);
    assert_eq!(made["base"]["name"], "main");
    let note = made["base"]["note"].as_str().unwrap();
    assert!(note.starts_with("origin could not be asked"), "{note}");
}

#[tokio::test]
async fn a_base_can_be_a_branch_only_the_remote_has_a_tag_a_commit_or_the_folder() {
    let repo = Cloned::new();
    let first = git(&repo.project, &["rev-parse", "HEAD"]);
    git(&repo.project, &["tag", "v1"]);
    let release = repo.moves("release/2");
    for (name, base, commit, called) in [
        ("a", "release/2", &release, Some("origin/release/2")),
        ("b", "origin/release/2", &release, Some("origin/release/2")),
        ("c", "v1", &first, Some("v1")),
        ("d", &first[..10], &first, None),
        ("e", "HEAD", &first, Some("main")),
    ] {
        let made = repo.made(name, Some(base)).await;
        assert_eq!(repo.starts(&made), *commit, "{base}");
        assert_eq!(made["base"]["name"], json!(called), "{base}");
    }
    for bad in ["nothing-like-it", "--upload-pack=x", "HEAD~1", "origin/no"] {
        let made = repo.made("bad", Some(bad)).await;
        assert_eq!(made["ok"], false, "{bad}: {made}");
        assert!(!repo.dir.path().join("trees/repo/bad").exists());
    }
}

/// A mirror's refspecs write the remote's branches over the local ones. The
/// hub's fetch names its own.
#[tokio::test]
async fn a_fetch_never_moves_a_local_branch() {
    let repo = Cloned::new();
    git(
        &repo.project,
        &[
            "config",
            "remote.origin.fetch",
            "+refs/heads/*:refs/heads/*",
        ],
    );
    let before = git(&repo.project, &["rev-parse", "main"]);
    let new = repo.moves("main");
    let made = repo.made("mirror", None).await;
    assert_eq!(repo.starts(&made), new);
    assert_eq!(git(&repo.project, &["rev-parse", "main"]), before);
}

#[tokio::test]
async fn the_form_is_told_where_a_worktree_would_start() {
    use workspacer_hub::services::workspace::git::call;
    let repo = Cloned::new();
    let new = repo.moves("main");
    repo.moves("topic");
    git(&repo.project, &["branch", "local-only"]);
    let shown = call("worktrees.bases", json!({"cwd":repo.project}))
        .await
        .unwrap();
    assert_eq!(shown["start"]["name"], "origin/main", "{shown}");
    assert_eq!(shown["start"]["commit"], json!(new));
    assert_eq!(shown["branch"], "main");
    let branches = shown["branches"].as_array().unwrap();
    assert!(branches.contains(&json!("local-only")));
    assert!(branches.contains(&json!("main")));
    assert!(!branches.contains(&json!("origin/main")), "{shown}");
    let bad = call("worktrees.bases", json!({"cwd":repo.project,"base":"nope"}))
        .await
        .unwrap();
    assert!(bad["start"].is_null());
    assert!(bad["problem"].as_str().unwrap().contains("nope"), "{bad}");
}

async fn ask(method: &str, params: serde_json::Value) -> serde_json::Value {
    workspacer_hub::services::workspace::git::call(method, params)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_projects_worktrees_say_what_each_still_holds() {
    let repo = Cloned::new();
    let at = |made: &serde_json::Value| std::path::PathBuf::from(made["path"].as_str().unwrap());
    let own = |tree: &Path, args: &[&str]| {
        let who = ["-c", "user.name=A", "-c", "user.email=a@example.test"];
        git(tree, &[&who[..], args].concat())
    };
    let busy = at(&repo.made("busy", None).await);
    let merged = at(&repo.made("merged", None).await);
    let fresh = at(&repo.made("fresh", None).await);
    let gone = at(&repo.made("gone", None).await);
    let removed = at(&repo.made("removed", None).await);
    let landed = at(&repo.made("landed", None).await);

    own(&busy, &["commit", "-qm", "one", "--allow-empty"]);
    std::fs::write(busy.join("draft.txt"), "draft").unwrap();
    std::fs::write(busy.join(".gitignore"), "changed\n").unwrap();
    for tree in [&merged, &landed] {
        own(tree, &["commit", "-qm", "done", "--allow-empty"]);
        git(tree, &["push", "-q", "origin", "HEAD:main"]);
        git(&repo.project, &["fetch", "-q", "origin"]);
        if tree == &merged {
            own(&landed, &["rebase", "-q", "origin/main"]);
        }
    }
    own(&removed, &["commit", "-qm", "unfinished", "--allow-empty"]);
    // Deleted by hand, which git does not know; and the way git has.
    std::fs::remove_dir_all(&gone).unwrap();
    for tree in [&removed, &landed] {
        git(
            &repo.project,
            &["worktree", "remove", tree.to_str().unwrap()],
        );
    }

    // Asked from inside any of them, the answer is the same.
    let listed = ask("worktrees.list", json!({"cwd":fresh})).await;
    let rows = listed["worktrees"].as_array().unwrap();
    assert_eq!(rows.len(), 5, "{listed}");
    let row = |tree: &Path| {
        let name = tree.file_name().unwrap().to_str().unwrap();
        let ends = |r: &&serde_json::Value| Path::new(r["path"].as_str().unwrap()).ends_with(name);
        rows.iter().find(ends).unwrap()
    };
    assert_eq!(rows[0]["main"], true);
    assert!(Path::new(listed["root"].as_str().unwrap()).ends_with("repo"));
    let busy_row = row(&busy);
    assert_eq!(busy_row["branch"], "wks/busy");
    assert_eq!(busy_row["changes"], 2, "{busy_row}");
    assert_eq!(busy_row["unpushed"], 1);
    assert_eq!(busy_row["ahead"], 1);
    assert_eq!(busy_row["merged"], false);
    assert_eq!(busy_row["default"], "main");
    assert_eq!(row(&merged)["merged"], true, "{listed}");
    assert_eq!(row(&merged)["unpushed"], 0);
    assert_eq!(row(&fresh)["merged"], false, "nothing was ever done there");
    assert_eq!(row(&fresh)["changes"], 0);
    assert_eq!(row(&gone)["exists"], false);
    // A branch whose folder is gone is named while it holds something.
    let left = listed["branches"].as_array().unwrap();
    assert_eq!(left.len(), 1, "{listed}");
    assert_eq!(left[0]["branch"], "wks/removed");
    assert_eq!(left[0]["ahead"], 1);
    assert_eq!(left[0]["unpushed"], 1);

    let checked = ask("worktrees.check", json!({"cwd":busy.join("apps")})).await;
    assert_eq!(checked["changes"], 2, "{checked}");
    assert_eq!(checked["unpushed"], 1);
    let plain = ask("worktrees.check", json!({"cwd":repo.dir.path()})).await;
    assert_eq!(plain["exists"], true);
    assert!(plain["branch"].is_null());
}

/// `status.showUntrackedFiles=no` hides new files from the user's own
/// `git status`; a worktree that holds some is still not clean.
#[tokio::test]
async fn new_files_count_whatever_git_status_is_told_to_show() {
    let repo = Cloned::new();
    let made = repo.made("quiet", None).await;
    let tree = Path::new(made["path"].as_str().unwrap());
    git(
        &repo.project,
        &["config", "status.showUntrackedFiles", "no"],
    );
    std::fs::create_dir_all(tree.join("fresh")).unwrap();
    for name in ["fresh/a.txt", "fresh/b.txt"] {
        std::fs::write(tree.join(name), "new").unwrap();
    }
    assert_eq!(git(tree, &["status", "--porcelain"]), "");
    let checked = ask("worktrees.check", json!({"cwd":tree})).await;
    assert_eq!(checked["changes"], 2, "{checked}");
    let listed = ask("worktrees.list", json!({"cwd":repo.project})).await;
    let rows = listed["worktrees"].as_array().unwrap();
    let row = rows.iter().find(|row| row["branch"] == "wks/quiet");
    assert_eq!(row.unwrap()["changes"], 2, "{listed}");
}

#[tokio::test]
async fn a_deleted_worktree_is_made_again_from_its_branch() {
    let repo = Cloned::new();
    let service = plain_service(repo.dir.path());
    let restore = async |path: &Path, branch: &str| {
        let params = Restore {
            cwd: repo.project.to_str().unwrap().into(),
            path: path.to_str().unwrap().into(),
            branch: branch.into(),
        };
        service.restore(params).await
    };
    for (name, by_git) in [("by-hand", false), ("by-git", true)] {
        let made = repo.made(name, None).await;
        let tree = std::path::PathBuf::from(made["path"].as_str().unwrap());
        let branch = made["branch"].as_str().unwrap();
        git(&tree, &["config", "user.name", "Fixture"]);
        git(&tree, &["config", "user.email", "fixture@example.test"]);
        std::fs::write(tree.join("work.txt"), name).unwrap();
        git(&tree, &["add", "."]);
        git(&tree, &["commit", "-qm", "work"]);
        let head = git(&tree, &["rev-parse", "HEAD"]);
        assert!(restore(&tree, branch).await.is_err(), "it is still there");
        if by_git {
            git(
                &repo.project,
                &["worktree", "remove", tree.to_str().unwrap()],
            );
        } else {
            std::fs::remove_dir_all(&tree).unwrap();
        }
        let before = repo.own();
        let checked = ask(
            "worktrees.check",
            json!({"cwd":tree,"project":repo.project}),
        )
        .await;
        assert_eq!(checked["exists"], false);
        assert_eq!(checked["project"], true);
        assert_eq!(checked["branch"], branch, "{checked}");
        assert!(restore(&tree, "main").await.is_err());
        assert!(!tree.exists());
        let again = restore(&tree, branch).await.unwrap();
        assert_eq!(again["branch"], branch);
        assert_eq!(git(&tree, &["rev-parse", "HEAD"]), head);
        assert_eq!(git(&tree, &["status", "--porcelain"]), "");
        assert_eq!(
            std::fs::read_to_string(tree.join("work.txt")).unwrap(),
            name
        );
        assert_eq!(repo.own(), before, "the project folder is as it was");
    }

    // Another folder has the branch now, or the branch is gone: no.
    let made = repo.made("taken", None).await;
    let tree = std::path::PathBuf::from(made["path"].as_str().unwrap());
    std::fs::remove_dir_all(&tree).unwrap();
    git(&repo.project, &["worktree", "prune"]);
    git(&repo.project, &["checkout", "-q", "wks/taken"]);
    let error = restore(&tree, "wks/taken").await.unwrap_err().to_string();
    assert!(error.contains("is checked out in"), "{error}");
    git(&repo.project, &["checkout", "-q", "main"]);
    git(&repo.project, &["branch", "-qD", "wks/taken"]);
    let checked = ask(
        "worktrees.check",
        json!({"cwd":tree,"project":repo.project}),
    )
    .await;
    assert!(checked["branch"].is_null(), "{checked}");
    // Not a folder this hub ever had.
    let outside = repo.dir.path().join("elsewhere/by-hand");
    assert!(restore(&outside, "wks/by-hand").await.is_err());
    assert!(!outside.exists());
}

#[tokio::test]
async fn updating_main_moves_only_main_and_only_forward() {
    let repo = Cloned::new();
    let tree = repo.made("done", None).await;
    let tree = Path::new(tree["path"].as_str().unwrap());
    let head = git(tree, &["rev-parse", "HEAD"]);
    let new = repo.moves("main");
    std::fs::write(repo.project.join("draft.txt"), "mine").unwrap();
    // Checked out in the project folder: moved there, as a pull would.
    let updated = ask("git.updateDefault", json!({"cwd":tree})).await;
    assert_eq!(updated["branch"], "main");
    assert_eq!(updated["commits"], 1, "{updated}");
    assert!(Path::new(updated["path"].as_str().unwrap()).ends_with("repo"));
    assert_eq!(git(&repo.project, &["rev-parse", "HEAD"]), new);
    assert!(repo.project.join("draft.txt").is_file());
    assert_eq!(git(tree, &["rev-parse", "HEAD"]), head, "not the worktree");

    // Checked out nowhere: only the branch moves.
    git(&repo.project, &["checkout", "-q", "-b", "mine"]);
    let newer = repo.moves("main");
    let updated = ask("git.updateDefault", json!({"cwd":repo.project})).await;
    assert!(updated["path"].is_null(), "{updated}");
    assert_eq!(git(&repo.project, &["rev-parse", "main"]), newer);
    assert_eq!(git(&repo.project, &["rev-parse", "HEAD"]), new);

    // Commits of its own on both sides: refused, and nothing moves.
    git(&repo.project, &["checkout", "-q", "main"]);
    git(&repo.project, &["commit", "-qm", "own", "--allow-empty"]);
    let own = git(&repo.project, &["rev-parse", "HEAD"]);
    repo.moves("main");
    git(&repo.project, &["fetch", "-q", "origin"]);
    let refused = workspacer_hub::services::workspace::git::call(
        "git.updateDefault",
        json!({"cwd":repo.project}),
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(refused.contains("1 commit"), "{refused}");
    assert_eq!(git(&repo.project, &["rev-parse", "HEAD"]), own);
}
