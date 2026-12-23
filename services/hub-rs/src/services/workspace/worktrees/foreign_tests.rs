//! The order in which a worktree of somebody else's code is made, and what is
//! left of it when that stops part-way.
use super::*;

fn git(cwd: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .current_dir(cwd)
        .args(["-c", "user.name=T", "-c", "user.email=t@example.test"])
        .args(args)
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "{args:?}: {error}");
    String::from_utf8(out.stdout).unwrap().trim().into()
}

struct Fixture {
    _dir: tempfile::TempDir,
    project: PathBuf,
    trees: PathBuf,
    /// The pull request's commit, with one file in it.
    head: PullRequestHead,
    service: Arc<Worktrees>,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        // As a user would write it: git takes a Windows `\\?\C:\…` for an ssh
        // host.
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let base = PathBuf::from(paths::git_argument(&base).unwrap());
        let project = base.join("repo");
        std::fs::create_dir(&project).unwrap();
        git(&project, &["init", "-q"]);
        std::fs::write(project.join("ours.txt"), "ours").unwrap();
        git(&project, &["add", "."]);
        git(&project, &["commit", "-qm", "ours"]);
        git(&base, &["clone", "-q", "repo", "theirs"]);
        let theirs = base.join("theirs");
        std::fs::write(theirs.join("theirs.txt"), "theirs").unwrap();
        git(&theirs, &["add", "."]);
        git(&theirs, &["commit", "-qm", "theirs"]);
        git(&theirs, &["update-ref", "refs/pull/7/head", "HEAD"]);
        let trees = base.join("trees");
        let config = Arc::new(Config::open(base.join("config.yaml")));
        config
            .save(json!({"agents":{"worktreeRoot":trees}}), true)
            .unwrap();
        Self {
            service: Worktrees::new(base.join("home"), config),
            head: PullRequestHead {
                url: theirs.to_str().unwrap().into(),
                reference: "refs/pull/7/head".into(),
            },
            project,
            trees,
            _dir: dir,
        }
    }
    fn at(&self, hook: impl FnMut(Step, &Path) -> Result<()> + Send + 'static) {
        *self.service.at.lock().unwrap() = Some(Box::new(hook));
    }
    fn tree(&self) -> PathBuf {
        self.trees.join("repo/review")
    }
    async fn review(&self) -> Result<Created> {
        self.service
            .create_review(&self.project, "Review", &self.head)
            .await
    }
    /// The project's refs and worktrees.
    fn state(&self) -> String {
        git(&self.project, &["for-each-ref"]) + &git(&self.project, &["worktree", "list"])
    }
}

/// Nothing but Git's own marker is in it, and nothing is on its branch.
fn nothing_there(tree: &Path) {
    let names: Vec<_> = std::fs::read_dir(tree)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names, [".git"]);
    assert_eq!(git(tree, &["ls-tree", "-r", "HEAD"]), "");
}

#[tokio::test]
async fn the_mark_is_there_before_any_of_their_files() {
    let fixture = Fixture::new();
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let steps = seen.clone();
    fixture.at(move |step, tree| {
        nothing_there(tree);
        steps.lock().unwrap().push((step, review_worktree(tree)));
        Ok(())
    });
    let created = fixture.review().await.unwrap();
    assert_eq!(created.result["ok"], true, "{}", created.result);
    drop(created.reservation);
    let order = [(Step::Added, false), (Step::Marked, true)];
    assert_eq!(*seen.lock().unwrap(), order);
    let tree = fixture.tree();
    assert!(tree.join("theirs.txt").is_file() && review_worktree(&tree));
    assert_eq!(git(&tree, &["status", "--porcelain"]), "");

    // The same for a worktree made from it.
    let from = json!({"repoCwd":tree,"name":"child"});
    let child = fixture.service.create_reserved(from).await.unwrap();
    assert_eq!(child.result["ok"], true, "{}", child.result);
    assert_eq!(seen.lock().unwrap()[2..], order);
    let child = PathBuf::from(child.result["path"].as_str().unwrap());
    assert!(child.join("theirs.txt").is_file() && review_worktree(&child));

    // The project's own is made as ever: files at once, no mark.
    let from = json!({"repoCwd":fixture.project,"name":"own"});
    let own = fixture.service.create_reserved(from).await.unwrap();
    assert_eq!(own.result["ok"], true, "{}", own.result);
    assert_eq!(seen.lock().unwrap().len(), 4);
    let own = PathBuf::from(own.result["path"].as_str().unwrap());
    assert!(own.join("ours.txt").is_file() && !review_worktree(&own));
}

/// The hub going away between two steps, which no cleanup follows.
#[tokio::test]
async fn one_left_half_way_is_marked_or_has_nothing_of_theirs() {
    for stop in [Step::Added, Step::Marked] {
        let fixture = Fixture::new();
        fixture.at(move |step, _| {
            assert_ne!(step, stop, "stopped here");
            Ok(())
        });
        let (service, project, head) = (
            fixture.service.clone(),
            fixture.project.clone(),
            fixture.head.clone(),
        );
        let stopped =
            tokio::spawn(async move { service.create_review(&project, "Review", &head).await })
                .await;
        assert!(stopped.is_err_and(|error| error.is_panic()));
        let tree = fixture.tree();
        nothing_there(&tree);
        assert_eq!(review_worktree(&tree), stop == Step::Marked);
        if stop == Step::Marked {
            // Some of the files made it.
            std::fs::write(tree.join("theirs.txt"), "the").unwrap();
            assert!(review_worktree(&tree));
        }
    }
}

#[tokio::test]
async fn a_failure_part_way_leaves_neither_worktree_nor_branch() {
    for stop in [Step::Added, Step::Marked] {
        let fixture = Fixture::new();
        let before = fixture.state();
        fixture.at(move |step, _| {
            if step == stop {
                bail!("the disk is full");
            }
            Ok(())
        });
        let created = fixture.review().await.unwrap();
        assert_eq!(created.result["ok"], false);
        assert_eq!(created.result["error"], "the disk is full");
        assert!(created.reservation.is_none() && !fixture.tree().exists());
        assert_eq!(fixture.state(), before);
    }

    // Git itself failing on one of the files: no filesystem takes this name.
    let fixture = Fixture::new();
    let theirs = PathBuf::from(&fixture.head.url);
    let blob = git(&theirs, &["rev-parse", "HEAD:theirs.txt"]);
    let entry = format!("100644,{blob},{}", "n".repeat(300));
    git(&theirs, &["update-index", "--add", "--cacheinfo", &entry]);
    git(&theirs, &["commit", "-qm", "long"]);
    git(&theirs, &["update-ref", "refs/pull/7/head", "HEAD"]);
    let before = fixture.state();
    let created = fixture.review().await.unwrap();
    assert_eq!(created.result["ok"], false, "{}", created.result);
    assert_ne!(created.result["error"], "");
    assert!(!fixture.tree().exists());
    assert_eq!(fixture.state(), before);
}

#[tokio::test]
async fn a_review_records_no_start_but_a_worktree_made_from_it_does() {
    let fixture = Fixture::new();
    let review = fixture.review().await.unwrap();
    assert_eq!(review.result["ok"], true, "{}", review.result);
    let recorded = || {
        let listed = git(&fixture.project, &["config", "--local", "--list"]);
        let mut found = listed.lines().filter(|l| l.contains("workspacerbase"));
        let first = found.next().map(str::to_owned);
        assert_eq!(found.next(), None);
        first
    };
    assert_eq!(recorded(), None);
    // So Review compares it with the default branch: the whole pull request.
    let reply =
        crate::services::workspace::git::call("git.branchChanges", json!({"cwd":fixture.tree()}))
            .await
            .unwrap();
    assert_eq!(reply["base"]["source"], "closest", "{reply}");
    assert_eq!(reply["files"].as_array().unwrap().len(), 1, "{reply}");
    assert_eq!(reply["files"][0]["path"], "theirs.txt");
    drop(review);
    let created = fixture
        .service
        .create_reserved(json!({"repoCwd":fixture.tree(),"name":"Follow"}))
        .await
        .unwrap();
    assert_eq!(created.result["ok"], true, "{}", created.result);
    let head = git(&fixture.tree(), &["rev-parse", "HEAD"]);
    assert_eq!(
        recorded(),
        Some(format!("branch.wks/follow.workspacerbase={head}"))
    );
}
