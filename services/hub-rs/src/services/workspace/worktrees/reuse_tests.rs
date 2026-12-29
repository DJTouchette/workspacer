use super::*;

struct Fixture {
    _dir: tempfile::TempDir,
    project: PathBuf,
    service: Arc<Worktrees>,
}

fn run(cwd: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(["-c", "user.name=F", "-c", "user.email=f@example.test"])
        .args(args)
        .current_dir(cwd)
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "git {args:?}: {error}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}
fn commit(cwd: &Path, file: &str) -> String {
    std::fs::write(cwd.join(file), file).unwrap();
    run(cwd, &["add", "-A"]);
    run(cwd, &["commit", "-qm", file]);
    run(cwd, &["rev-parse", "HEAD"])
}

impl Fixture {
    /// A project cloned from a remote of its own.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let home = std::fs::canonicalize(dir.path()).unwrap();
        let (remote, project) = (home.join("remote.git"), home.join("project"));
        std::fs::create_dir(&project).unwrap();
        run(&home, &["init", "-q", "--bare", "-b", "main", "remote.git"]);
        run(&project, &["init", "-q", "-b", "main"]);
        std::fs::write(project.join(".gitignore"), "ignored\n").unwrap();
        commit(&project, "first");
        run(
            &project,
            &[
                "remote",
                "add",
                "origin",
                &paths::git_argument(&remote).unwrap(),
            ],
        );
        run(&project, &["push", "-q", "-u", "origin", "main"]);
        run(&project, &["remote", "set-head", "origin", "main"]);
        let config = Arc::new(Config::open(home.join("config.yaml")));
        config
            .save(json!({"agents":{"worktreeRoot":home.join("trees")}}), true)
            .unwrap();
        Self {
            service: Worktrees::new(home.join("home"), config),
            project,
            _dir: dir,
        }
    }
    async fn made(&self, job: &str, sessions: Value) -> Value {
        let created = self
            .service
            .create_for_job(
                json!({"repoCwd":self.project,"name":"Tidy"}),
                job,
                || async { CleanupState::read(sessions.clone(), &json!([])) },
                &|_, _, _| {},
            )
            .await
            .unwrap();
        assert_eq!(created.result["ok"], true, "{}", created.result);
        assert!(created.reservation.is_some());
        created.result
    }
}
fn at(result: &Value) -> PathBuf {
    PathBuf::from(result["path"].as_str().unwrap())
}

#[tokio::test]
async fn a_job_takes_its_clean_worktree_again_on_fresh_code() {
    let fixture = Fixture::new();
    let first = fixture.made("job", json!([])).await;
    assert_eq!(first["branch"], "wks/tidy");
    assert!(first.get("reused").is_none());
    std::fs::write(at(&first).join("ignored"), "mine").unwrap();

    let tip = commit(&fixture.project, "second");
    run(&fixture.project, &["push", "-q"]);
    let again = fixture.made("job", json!([])).await;
    assert_eq!((at(&again), &again["reused"]), (at(&first), &json!(true)));
    // Nothing was ever committed on its branch, so that moves on too.
    assert_eq!(again["branch"], "wks/tidy");
    assert_eq!(run(&at(&again), &["rev-parse", "HEAD"]), tip);
    assert!(at(&again).join("second").is_file());
    assert_eq!(
        std::fs::read_to_string(at(&again).join("ignored")).unwrap(),
        "mine"
    );
    let key = "branch.wks/tidy.workspacerBase";
    assert_eq!(run(&fixture.project, &["config", "--get", key]), tip);

    // Only its own: neither another job's nor an ordinary launch's.
    let other = fixture.made("other", json!([])).await;
    assert_ne!(at(&other), at(&first));
    assert!(other.get("reused").is_none());
}

#[tokio::test]
async fn pushed_work_keeps_its_branch_and_the_next_run_gets_a_new_one() {
    let fixture = Fixture::new();
    let first = fixture.made("job", json!([])).await;
    let work = commit(&at(&first), "work");
    run(&at(&first), &["push", "-q", "-u", "origin", "wks/tidy"]);

    let again = fixture.made("job", json!([])).await;
    assert_eq!(at(&again), at(&first));
    let branch = again["branch"].as_str().unwrap();
    assert!(branch.starts_with("wks/tidy-"), "{branch}");
    assert!(!at(&again).join("work").exists(), "it starts on fresh code");
    // The pull request's branch is where the earlier run left it.
    assert_eq!(run(&fixture.project, &["rev-parse", "wks/tidy"]), work);
}

#[tokio::test]
async fn a_worktree_that_holds_work_is_left_exactly_as_it_is() {
    type Leave = fn(&Path);
    let cases: &[(&str, Leave)] = &[
        ("an edit", |at| {
            std::fs::write(at.join("first"), "edited").unwrap()
        }),
        ("a staged edit", |at| {
            std::fs::write(at.join("first"), "edited").unwrap();
            run(at, &["add", "-A"]);
        }),
        ("a new file", |at| {
            std::fs::write(at.join("new"), "new").unwrap()
        }),
        ("a new file git was told not to list", |at| {
            run(at, &["config", "status.showUntrackedFiles", "no"]);
            std::fs::write(at.join("new"), "new").unwrap();
        }),
        ("a hidden edit", |at| {
            run(at, &["update-index", "--assume-unchanged", "first"]);
            std::fs::write(at.join("first"), "edited").unwrap();
        }),
        ("an unpushed commit", |at| {
            commit(at, "work");
        }),
        ("an unpushed commit on no branch", |at| {
            run(at, &["checkout", "-q", "--detach"]);
            commit(at, "work");
        }),
        ("a commit made after the push", |at| {
            commit(at, "work");
            run(at, &["push", "-q", "-u", "origin", "wks/tidy"]);
            commit(at, "more");
        }),
        ("a bisect", |at| {
            run(at, &["bisect", "start"]);
        }),
        ("a lock", |at| {
            run(at, &["worktree", "lock", "."]);
        }),
    ];
    for (what, leave) in cases {
        let fixture = Fixture::new();
        let first = fixture.made("job", json!([])).await;
        leave(&at(&first));
        let look = || {
            let status = run(
                &at(&first),
                &["status", "--porcelain=v2", "--branch", "-uall"],
            );
            (status, std::fs::read(at(&first).join("first")).unwrap())
        };
        let before = look();
        let second = fixture.made("job", json!([])).await;
        assert_ne!(at(&second), at(&first), "{what}");
        assert_eq!(look(), before, "{what}");
    }
}

#[tokio::test]
async fn a_worktree_somebody_is_in_is_not_taken() {
    let fixture = Fixture::new();
    let first = fixture.made("job", json!([])).await;
    let session = |mode: &str| {
        json!([{"session_id":"s","mode":mode,"cwd":at(&first).join("."),
            "updated_at":"2020-01-01T00:00:00Z"}])
    };
    // It finished its turn, but its session is still open.
    let second = fixture.made("job", session("input")).await;
    assert_ne!(at(&second), at(&first));

    // Who is there is not known: neither is taken.
    let created = fixture
        .service
        .create_for_job(
            json!({"repoCwd":fixture.project,"name":"Tidy"}),
            "job",
            || async { Err(anyhow!("away")) },
            &|_, _, _| {},
        )
        .await
        .unwrap();
    assert!(created.result.get("reused").is_none());

    // Its session is over. Going on with it would now mix two runs' work.
    assert_eq!(taken_over(&at(&first), &["s"]), None);
    let again = fixture.made("job", session("stopped")).await;
    assert_eq!(again["reused"], true);
    assert_eq!(at(&again), at(&first));
    let inside = at(&first).join("folder");
    std::fs::create_dir(&inside).unwrap();
    for cwd in [at(&first), inside] {
        assert!(
            taken_over(&cwd, &["a fork of it", "s"])
                .unwrap()
                .contains("later run")
        );
        assert_eq!(taken_over(&cwd, &["the new run"]), None);
    }
    assert_eq!(taken_over(&fixture.project, &["s"]), None);
    assert_eq!(taken_over(&at(&second), &["s"]), None);

    // Made again after its folder was deleted, it is still that worktree.
    std::fs::remove_dir_all(at(&first)).unwrap();
    let restore = Restore {
        cwd: fixture.project.to_str().unwrap().into(),
        path: at(&first).to_str().unwrap().into(),
        branch: again["branch"].as_str().unwrap().into(),
    };
    fixture.service.restore(restore).await.unwrap();
    assert!(taken_over(&at(&first), &["s"]).is_some());
    assert_eq!(
        fixture.made("job", session("stopped")).await["reused"],
        true
    );
}

#[tokio::test]
async fn a_disk_numbered_anew_at_boot_does_not_strand_a_worktree() {
    let fixture = Fixture::new();
    let first = fixture.made("job", json!([])).await;
    let (_, git_dir) = artifact_cleanup::linked_worktree(&at(&first))
        .unwrap()
        .unwrap();
    let file = git_dir.join(WORKTREE_ALLOCATION);
    let mut record: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    record["dev"] = json!(1);
    std::fs::write(&file, record.to_string()).unwrap();
    assert_eq!(fixture.made("job", json!([])).await["reused"], true);
}

#[tokio::test]
async fn an_ignored_file_the_new_code_tracks_is_not_replaced() {
    let fixture = Fixture::new();
    let first = fixture.made("job", json!([])).await;
    std::fs::write(at(&first).join("ignored"), "mine").unwrap();
    std::fs::write(fixture.project.join("ignored"), "theirs").unwrap();
    run(&fixture.project, &["add", "-f", "ignored"]);
    run(&fixture.project, &["commit", "-qm", "tracked now"]);
    run(&fixture.project, &["push", "-q"]);

    let session = json!([{"session_id":"s","mode":"stopped","cwd":at(&first),
        "updated_at":"2020-01-01T00:00:00Z"}]);
    let second = fixture.made("job", session).await;
    assert_ne!(at(&second), at(&first));
    // It did not move, so its session can go on.
    assert_eq!(taken_over(&at(&first), &["s"]), None);
    assert_eq!(
        std::fs::read_to_string(at(&first).join("ignored")).unwrap(),
        "mine"
    );
}
