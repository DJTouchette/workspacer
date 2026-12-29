use serde_json::json;
use workspacer_hub::services::workspace::git::{call, format_action_error, numstat, porcelain};

mod lines;

/// A branch push never carries the turn checkpoint refs under
/// `refs/workspacer/` to the remote: they are outside `refs/heads`.
#[tokio::test]
async fn a_branch_push_never_publishes_checkpoint_refs() {
    if isolated("a_branch_push_never_publishes_checkpoint_refs") {
        return;
    }
    let directory = setup();
    let root = directory.path();
    std::fs::write(root.join("tracked.txt"), "one\n").unwrap();
    fixture_git(root, &["add", "-A"]);
    fixture_git(root, &["commit", "--quiet", "-m", "base"]);
    let head = fixture_git(root, &["rev-parse", "HEAD"]);
    fixture_git(
        root,
        &[
            "update-ref",
            "refs/workspacer/checkpoints/s1/1/start",
            &head,
        ],
    );
    let remote = tempfile::tempdir().unwrap();
    let template = tempfile::tempdir().unwrap();
    fixture_git(
        root,
        &[
            "init",
            "--bare",
            "--quiet",
            "--template",
            template.path().to_str().unwrap(),
            remote.path().to_str().unwrap(),
        ],
    );
    fixture_git(
        root,
        &["remote", "add", "origin", remote.path().to_str().unwrap()],
    );
    let cwd = root.to_str().unwrap();
    call("git.push", json!({"cwd":cwd})).await.unwrap();
    std::fs::write(root.join("tracked.txt"), "two\n").unwrap();
    fixture_git(root, &["commit", "--quiet", "-am", "two"]);
    call("git.push", json!({"cwd":cwd})).await.unwrap();
    let remote_refs = fixture_git(remote.path(), &["for-each-ref", "--format=%(refname)"]);
    assert!(remote_refs.contains("refs/heads/"), "{remote_refs}");
    assert!(!remote_refs.contains("refs/workspacer"), "{remote_refs}");
}

fn isolated(test: &str) -> bool {
    if std::env::var_os("WKS_GIT_FIXTURE_CHILD").is_some() {
        return false;
    }
    let root = tempfile::tempdir().unwrap();
    let empty = root.path().join("empty-config");
    std::fs::write(&empty, "").unwrap();
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", &exact_name!(test), "--nocapture"])
        .env("WKS_GIT_FIXTURE_CHILD", "1")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", &empty)
        .env("GIT_CONFIG_SYSTEM", &empty)
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0");
    for key in [
        "GIT_CONFIG",
        "GIT_CONFIG_COUNT",
        "GIT_CONFIG_PARAMETERS",
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_EXTERNAL_DIFF",
        "GIT_DIFF_OPTS",
        "GIT_SSH",
        "GIT_SSH_COMMAND",
        "GIT_EXEC_PATH",
        "GIT_AUTHOR_NAME",
        "GIT_AUTHOR_EMAIL",
        "GIT_COMMITTER_NAME",
        "GIT_COMMITTER_EMAIL",
        "GIT_AUTHOR_DATE",
        "GIT_COMMITTER_DATE",
    ] {
        command.env_remove(key);
    }
    assert!(
        command.status().unwrap().success(),
        "isolated git test {test}"
    );
    true
}
fn fixture_git(cwd: &std::path::Path, args: &[&str]) -> String {
    let mut command = std::process::Command::new("git");
    command.current_dir(cwd);
    for pair in workspacer_hub::services::workspace::files::GIT_NO_EXEC {
        command.args(["-c", pair]);
    }
    let output = command.args(args).output().unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().into()
}

fn setup() -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    let template = tempfile::tempdir().unwrap();
    fixture_git(
        directory.path(),
        &[
            "init",
            "--quiet",
            "--template",
            template.path().to_str().unwrap(),
        ],
    );
    let hooks = directory.path().join(".git/fixture-hooks");
    std::fs::create_dir(&hooks).unwrap();
    let attributes = directory.path().join(".git/fixture-attributes");
    std::fs::write(&attributes, "").unwrap();
    for args in [
        vec!["config", "user.name", "Fixture"],
        vec!["config", "user.email", "fixture@example.invalid"],
        vec!["config", "commit.gpgsign", "false"],
        vec!["config", "core.hooksPath", hooks.to_str().unwrap()],
        vec![
            "config",
            "core.attributesFile",
            attributes.to_str().unwrap(),
        ],
        vec!["config", "protocol.allow", "never"],
        vec!["config", "protocol.file.allow", "always"],
    ] {
        fixture_git(directory.path(), &args);
    }
    directory
}

#[test]
fn parsers_keep_rename_identity_binary_counts_and_embedded_newlines() {
    assert_eq!(
        porcelain("R  new name\0old name\0?? line\nbreak.txt\0"),
        vec![
            json!({"path":"new name","orig_path":"old name","staged":"R","unstaged":" "}),
            json!({"path":"line\nbreak.txt","staged":"?","unstaged":"?"})
        ]
    );
    assert_eq!(
        numstat("1\t2\tsrc/{old => new}/file\n-\t-\timage.png\n"),
        vec![
            json!({"path":"src/new/file","added":1,"deleted":2}),
            json!({"path":"image.png","added":null,"deleted":null})
        ]
    );
    assert!(
        format_action_error("fatal: no upstream branch", "fallback")
            .starts_with("No upstream branch is configured.")
    );
}

#[tokio::test]
async fn review_reads_and_mutations_use_the_selected_repository_and_cwd() {
    if isolated("review_reads_and_mutations_use_the_selected_repository_and_cwd") {
        return;
    }
    let directory = setup();
    let root = directory.path();
    let sub = root.join("sub");
    std::fs::create_dir(&sub).unwrap();
    std::fs::write(root.join("root.txt"), "root\n").unwrap();
    std::fs::write(sub.join("child.txt"), "child\n").unwrap();
    let diff = call(
        "git.diff",
        json!({"cwd":sub,"path":"root.txt","untracked":true}),
    )
    .await
    .unwrap();
    assert!(diff["diff"].as_str().unwrap().contains("+root"));
    call("git.stage", json!({"cwd":sub})).await.unwrap();
    // Paths are relative to the work tree, which status names for clients
    // that asked from a subdirectory.
    let from_sub = call("git.status", json!({"cwd":sub})).await.unwrap();
    assert_eq!(
        std::fs::canonicalize(from_sub["root"].as_str().unwrap()).unwrap(),
        std::fs::canonicalize(root).unwrap()
    );
    let status = call("git.status", json!({"cwd":root})).await.unwrap();
    let files = status["files"].as_array().unwrap();
    assert!(
        files
            .iter()
            .any(|f| f["path"] == "root.txt" && f["staged"] == "?")
    );
    assert!(
        files
            .iter()
            .any(|f| f["path"] == "sub/child.txt" && f["staged"] == "A")
    );
    call("git.commit", json!({"cwd":root,"message":"Fixture commit"}))
        .await
        .unwrap();
    let log = call("git.log", json!({"cwd":sub})).await.unwrap();
    assert_eq!(log["commits"][0]["subject"], "Fixture commit");
    let hash = log["commits"][0]["hash"].clone();
    assert!(
        call(
            "git.commitDiff",
            json!({"cwd":sub,"hash":hash,"path":"sub/child.txt"})
        )
        .await
        .unwrap()["diff"]
            .as_str()
            .unwrap()
            .contains("+child")
    );
    assert!(
        call(
            "git.diff",
            json!({"cwd":sub,"path":"../outside","untracked":true})
        )
        .await
        .is_err()
    );
    assert!(
        call(
            "git.commitDiff",
            json!({"cwd":root,"hash":"--output=outside"})
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn diff_refuses_symlink_escape_and_disables_external_diff_program() {
    if isolated("diff_refuses_symlink_escape_and_disables_external_diff_program") {
        return;
    }
    let directory = setup();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("private"), "private").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(outside.path(), directory.path().join("escape")).unwrap();
    #[cfg(windows)]
    std::os::windows::fs::symlink_dir(outside.path(), directory.path().join("escape"))
        .expect("Windows contract CI must provide symlink privilege");
    assert!(
        call(
            "git.diff",
            json!({"cwd":directory.path(),"path":"escape/private","untracked":true})
        )
        .await
        .is_err()
    );
    std::fs::write(directory.path().join("file"), "old\n").unwrap();
    call("git.stage", json!({"cwd":directory.path()}))
        .await
        .unwrap();
    call(
        "git.commit",
        json!({"cwd":directory.path(),"message":"old"}),
    )
    .await
    .unwrap();
    assert!(
        std::process::Command::new("git")
            .current_dir(directory.path())
            .args(["config", "diff.external", "this-program-must-not-exist"])
            .status()
            .unwrap()
            .success()
    );
    std::fs::write(directory.path().join("file"), "new\n").unwrap();
    let diff = call("git.diff", json!({"cwd":directory.path(),"path":"file"}))
        .await
        .unwrap();
    assert!(diff["diff"].as_str().unwrap().contains("+new"));
}

#[test]
fn all_legacy_porcelain_numstat_and_action_error_vectors_are_retained() {
    assert_eq!(
        porcelain(" M src/a.ts\0?? new.txt\0"),
        vec![
            json!({"path":"src/a.ts","staged":" ","unstaged":"M"}),
            json!({"path":"new.txt","staged":"?","unstaged":"?"})
        ]
    );
    assert_eq!(
        porcelain("R  new/path.ts\0old/path.ts\0 M other.ts\0")[1]["path"],
        "other.ts"
    );
    assert_eq!(porcelain(" M \0 M a\0").len(), 1);
    assert_eq!(
        porcelain("UU both.ts\0")[0],
        json!({"path":"both.ts","staged":"U","unstaged":"U"})
    );
    assert!(porcelain("é file\0").is_empty());
    for (input, expected) in [
        ("src/a.ts", "src/a.ts"),
        ("old.ts => new.ts", "new.ts"),
        ("src/{old => new}/a.ts", "src/new/a.ts"),
        ("src/{ => sub}/a.ts", "src/sub/a.ts"),
        ("src/{old => }/a.ts", "src/a.ts"),
    ] {
        assert_eq!(
            numstat(&format!("3\t1\t{input}\n"))[0],
            json!({"path":expected,"added":3,"deleted":1})
        );
    }
    for (raw, prefix) in [
        (
            "fatal: you have unmerged paths",
            "Merge conflicts need resolution",
        ),
        ("nothing to commit", "Nothing is staged"),
        ("no upstream branch", "No upstream branch"),
        ("non-fast-forward", "Push was rejected"),
        ("fetch first", "Push was rejected"),
        ("native detail", "native detail"),
    ] {
        let message = format_action_error(raw, "fallback");
        assert!(message.starts_with(prefix));
        assert!(message.contains(raw));
    }
    assert_eq!(format_action_error("   ", "fallback"), "fallback");
}

#[tokio::test]
async fn malformed_requests_never_turn_into_mutations_and_empty_repo_is_distinct() {
    if isolated("malformed_requests_never_turn_into_mutations_and_empty_repo_is_distinct") {
        return;
    }
    let directory = setup();
    let root = directory.path();
    std::fs::write(root.join("keep.txt"), "not staged\n").unwrap();
    for (method, patch) in [
        ("git.stage", json!({"path":17})),
        ("git.stage", json!({"Path":"keep.txt"})),
        ("git.diff", json!({"ſtaged":true})),
        ("git.diff", json!({"untracKed":true})),
        ("git.unstage", json!({"path":false})),
        ("git.diff", json!({"staged":"false"})),
        ("git.diff", json!({"untracked":[]})),
        ("git.numstat", json!({"staged":0})),
        ("git.log", json!({"limit":1.5})),
        ("git.commit", json!({"message":17})),
    ] {
        let mut params = json!({"cwd":root});
        params
            .as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        assert!(call(method, params).await.is_err(), "{method}");
    }
    assert_eq!(
        call("git.status", json!({"cwd":root})).await.unwrap()["files"][0]["staged"],
        "?"
    );
    assert_eq!(
        call("git.log", json!({"cwd":root})).await.unwrap(),
        json!({"commits":[]})
    );
    assert!(
        call(
            "git.numstat",
            json!({"cwd":root,"path":"../../outside","untracked":true})
        )
        .await
        .unwrap()["files"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let outside = tempfile::tempdir().unwrap();
    let error = call("git.status", json!({"cwd":outside.path()}))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("not inside a git work tree"), "{error}");
}

#[tokio::test]
async fn stage_delete_unstage_commit_and_local_push_preserve_selected_cwd() {
    if isolated("stage_delete_unstage_commit_and_local_push_preserve_selected_cwd") {
        return;
    }
    let directory = setup();
    let root = directory.path();
    let front = root.join("frontend");
    let back = root.join("backend");
    std::fs::create_dir(&front).unwrap();
    std::fs::create_dir(&back).unwrap();
    std::fs::write(front.join("tracked.ts"), "old\n").unwrap();
    std::fs::write(back.join("tracked.ts"), "other\n").unwrap();
    call("git.stage", json!({"cwd":root})).await.unwrap();
    call("git.commit", json!({"cwd":root,"message":"initial"}))
        .await
        .unwrap();
    std::fs::remove_file(front.join("tracked.ts")).unwrap();
    std::fs::write(front.join("untracked.txt"), "brand new line\n").unwrap();
    std::fs::write(back.join("tracked.ts"), "leave unstaged\n").unwrap();
    call("git.stage", json!({"cwd":front})).await.unwrap();
    let staged = fixture_git(
        root,
        &["diff", "--no-ext-diff", "--cached", "--name-status"],
    );
    assert!(
        staged.contains("D\tfrontend/tracked.ts")
            && staged.contains("A\tfrontend/untracked.txt")
            && !staged.contains("backend/"),
        "{staged}"
    );
    call(
        "git.unstage",
        json!({"cwd":front,"path":"frontend/untracked.txt"}),
    )
    .await
    .unwrap();
    assert!(
        !fixture_git(root, &["diff", "--no-ext-diff", "--cached", "--name-only"])
            .contains("untracked.txt")
    );
    call(
        "git.stage",
        json!({"cwd":front,"path":"frontend/untracked.txt"}),
    )
    .await
    .unwrap();
    call("git.commit", json!({"cwd":front,"message":"review action"}))
        .await
        .unwrap();
    let hash = fixture_git(root, &["rev-parse", "HEAD"]);
    assert!(
        call(
            "git.commitDiff",
            json!({"cwd":front,"hash":hash,"path":"frontend/untracked.txt"})
        )
        .await
        .unwrap()["diff"]
            .as_str()
            .unwrap()
            .contains("+brand new line")
    );
    let remote = tempfile::tempdir().unwrap();
    let template = tempfile::tempdir().unwrap();
    fixture_git(
        root,
        &[
            "init",
            "--bare",
            "--quiet",
            "--template",
            template.path().to_str().unwrap(),
            remote.path().to_str().unwrap(),
        ],
    );
    fixture_git(
        root,
        &["remote", "add", "origin", remote.path().to_str().unwrap()],
    );
    let branch = fixture_git(root, &["branch", "--show-current"]);
    // No upstream is configured: the first push publishes the branch and
    // tracks it, as an agent's fresh worktree branch needs.
    call("git.push", json!({"cwd":front})).await.unwrap();
    assert_eq!(
        fixture_git(root, &["config", &format!("branch.{branch}.remote")]),
        "origin"
    );
    assert_eq!(
        fixture_git(
            remote.path(),
            &["rev-parse", &format!("refs/heads/{branch}")]
        ),
        hash
    );
}

#[tokio::test]
#[cfg(any(unix, windows))]
async fn canonical_symlink_cwd_is_used_instead_of_reopening_the_requested_spelling() {
    if isolated("canonical_symlink_cwd_is_used_instead_of_reopening_the_requested_spelling") {
        return;
    }
    let directory = setup();
    let root = directory.path();
    let cwd = root.join("frontend");
    std::fs::create_dir_all(cwd.join("sub")).unwrap();
    std::fs::create_dir(cwd.join("real")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(cwd.join("real"), cwd.join("sub/link")).unwrap();
    #[cfg(windows)]
    std::os::windows::fs::symlink_dir(cwd.join("real"), cwd.join("sub/link"))
        .expect("Windows contract CI must provide symlink privilege");
    std::fs::write(cwd.join("tracked.ts"), "old\n").unwrap();
    call("git.stage", json!({"cwd":root})).await.unwrap();
    call("git.commit", json!({"cwd":root,"message":"initial"}))
        .await
        .unwrap();
    std::fs::write(cwd.join("tracked.ts"), "old\nnew\n").unwrap();
    std::fs::write(cwd.join("untracked.txt"), "untracked\n").unwrap();
    let requested = format!("{}/../nope/../", cwd.join("sub/link").display());
    let status = call("git.status", json!({"cwd":requested})).await.unwrap();
    assert!(status["branch"].is_string());
    assert_eq!(
        status["branch"].as_str(),
        Some(fixture_git(root, &["branch", "--show-current"]).trim())
    );
    assert!(
        status["files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["path"] == "frontend/untracked.txt" && f["staged"] == "?")
    );
    let log = call("git.log", json!({"cwd":requested,"limit":5}))
        .await
        .unwrap();
    assert_eq!(log["commits"][0]["subject"], "initial");
    assert!(log["commits"][0]["authoredAt"].as_i64().unwrap() > 0);
    let stat = call("git.numstat", json!({"cwd":requested})).await.unwrap();
    assert_eq!(
        stat["files"][0],
        json!({"path":"frontend/tracked.ts","added":1,"deleted":0})
    );
    let diff = call(
        "git.diff",
        json!({"cwd":requested,"path":"frontend/tracked.ts"}),
    )
    .await
    .unwrap();
    assert!(diff["diff"].as_str().unwrap().contains("+new"));
}

#[test]
#[cfg(unix)]
fn file_listing_uses_the_fixed_execution_prefix_on_its_actual_git_child() {
    if isolated("file_listing_uses_the_fixed_execution_prefix_on_its_actual_git_child") {
        return;
    }
    if let Some(repo) = std::env::var_os("WKS_GIT_PREFIX_REPO") {
        let root = std::path::PathBuf::from(repo);
        let result = workspacer_hub::services::workspace::files::call(
            "fs.listEntries",
            json!({"path":root}),
            &root,
        )
        .unwrap();
        assert!(
            result["entries"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["name"] == "keep.txt")
        );
        assert!(
            !result["entries"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["name"] == "ignored.log")
        );
        let argv =
            std::fs::read_to_string(std::env::var_os("WKS_GIT_PREFIX_ARGS").unwrap()).unwrap();
        let argv: Vec<_> = argv.lines().collect();
        let expected: Vec<_> = workspacer_hub::services::workspace::files::GIT_NO_EXEC
            .iter()
            .flat_map(|pair| ["-c", *pair])
            .collect();
        assert_eq!(&argv[..expected.len()], expected);
        assert_eq!(
            &argv[expected.len()..],
            [
                "-c",
                "core.quotePath=false",
                "check-ignore",
                "-z",
                "--stdin"
            ]
        );
        return;
    }
    let directory = setup();
    let witness = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join("keep.txt"), "kept").unwrap();
    std::fs::write(directory.path().join("ignored.log"), "ignored").unwrap();
    std::fs::write(directory.path().join(".gitignore"), "*.log\n").unwrap();
    let original_path = std::env::var_os("PATH").unwrap();
    let real = std::env::split_paths(&original_path)
        .map(|dir| dir.join("git"))
        .find(|path| path.is_file())
        .unwrap();
    let wrapper = witness.path().join("git");
    // Authored fixture wrapper only records argv, then execs the real binary.
    std::fs::write(&wrapper,"#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$WKS_GIT_PREFIX_ARGS\"\nexec \"$WKS_GIT_PREFIX_REAL\" \"$@\"\n").unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = std::env::join_paths(
        std::iter::once(witness.path().to_path_buf()).chain(std::env::split_paths(&original_path)),
    )
    .unwrap();
    assert!(
        std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &exact_name!(
                    "file_listing_uses_the_fixed_execution_prefix_on_its_actual_git_child"
                ),
                "--nocapture"
            ])
            .env("PATH", path)
            .env("WKS_GIT_PREFIX_REPO", directory.path())
            .env("WKS_GIT_PREFIX_ARGS", witness.path().join("args"))
            .env("WKS_GIT_PREFIX_REAL", real)
            .status()
            .unwrap()
            .success()
    );
}

#[tokio::test]
async fn pull_fast_forwards_and_discard_reverts_one_file_only() {
    if isolated("pull_fast_forwards_and_discard_reverts_one_file_only") {
        return;
    }
    // A bare remote with one commit, our clone (`root`), and a second clone
    // that moves the remote ahead.
    let directory = setup();
    let root = directory.path();
    std::fs::write(root.join("tracked.txt"), "one\n").unwrap();
    std::fs::write(root.join("staged.txt"), "base\n").unwrap();
    fixture_git(root, &["add", "-A"]);
    fixture_git(root, &["commit", "--quiet", "-m", "base"]);
    let remote = tempfile::tempdir().unwrap();
    let template = tempfile::tempdir().unwrap();
    fixture_git(
        root,
        &[
            "init",
            "--bare",
            "--quiet",
            "--template",
            template.path().to_str().unwrap(),
            remote.path().to_str().unwrap(),
        ],
    );
    fixture_git(
        root,
        &["remote", "add", "origin", remote.path().to_str().unwrap()],
    );
    let cwd = root.to_str().unwrap();
    call("git.push", json!({"cwd":cwd})).await.unwrap();
    let branch = fixture_git(root, &["branch", "--show-current"]);
    let other = tempfile::tempdir().unwrap();
    let other_repo = other.path().join("clone");
    fixture_git(
        other.path(),
        &[
            "clone",
            "--quiet",
            "--template",
            template.path().to_str().unwrap(),
            remote.path().to_str().unwrap(),
            other_repo.to_str().unwrap(),
        ],
    );
    for args in [
        vec!["config", "user.name", "Fixture"],
        vec!["config", "user.email", "fixture@example.invalid"],
        vec!["config", "commit.gpgsign", "false"],
    ] {
        fixture_git(&other_repo, &args);
    }
    std::fs::write(other_repo.join("upstream.txt"), "from upstream\n").unwrap();
    fixture_git(&other_repo, &["add", "-A"]);
    fixture_git(&other_repo, &["commit", "--quiet", "-m", "upstream"]);
    fixture_git(&other_repo, &["push", "--quiet", "origin", &branch]);
    let upstream = fixture_git(&other_repo, &["rev-parse", "HEAD"]);

    // Pull fast-forwards to what the other clone pushed.
    call("git.pull", json!({"cwd":cwd})).await.unwrap();
    assert_eq!(fixture_git(root, &["rev-parse", "HEAD"]), upstream);
    assert!(root.join("upstream.txt").exists());

    // Diverged: a local commit and a new upstream commit refuse to
    // fast-forward, with the hint, and leave HEAD alone.
    std::fs::write(root.join("local.txt"), "local\n").unwrap();
    fixture_git(root, &["add", "-A"]);
    fixture_git(root, &["commit", "--quiet", "-m", "local"]);
    let local = fixture_git(root, &["rev-parse", "HEAD"]);
    std::fs::write(other_repo.join("upstream.txt"), "moved again\n").unwrap();
    fixture_git(&other_repo, &["commit", "--quiet", "-am", "again"]);
    fixture_git(&other_repo, &["push", "--quiet", "origin", &branch]);
    let error = call("git.pull", json!({"cwd":cwd}))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("cannot be fast-forwarded"), "{error}");
    assert_eq!(fixture_git(root, &["rev-parse", "HEAD"]), local);

    // Discard: the unstaged edit goes back to the index; a staged edit on
    // another file is kept; an untracked file is deleted.
    std::fs::write(root.join("tracked.txt"), "edited\n").unwrap();
    std::fs::write(root.join("staged.txt"), "staged edit\n").unwrap();
    fixture_git(root, &["add", "staged.txt"]);
    std::fs::write(root.join("scratch.txt"), "scratch\n").unwrap();
    call("git.discard", json!({"cwd":cwd,"path":"tracked.txt"}))
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("tracked.txt")).unwrap(),
        "one\n"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("staged.txt")).unwrap(),
        "staged edit\n"
    );
    call("git.discard", json!({"cwd":cwd,"path":"scratch.txt"}))
        .await
        .unwrap();
    assert!(!root.join("scratch.txt").exists());

    // Refusals: no path, a folder, a clean file, and a path outside the
    // repository never reach a destructive git command.
    std::fs::create_dir(root.join("dir")).unwrap();
    std::fs::write(root.join("dir/keep.txt"), "keep\n").unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("x.txt"), "x\n").unwrap();
    for path in [
        "".to_owned(),
        "dir".to_owned(),
        "tracked.txt".to_owned(),
        outside.path().join("x.txt").to_str().unwrap().to_owned(),
    ] {
        assert!(
            call("git.discard", json!({"cwd":cwd,"path":path}))
                .await
                .is_err(),
            "discard {path:?} must be refused"
        );
    }
    assert!(root.join("dir/keep.txt").exists());
    assert!(outside.path().join("x.txt").exists());
}

/// A tracked link is itself what changed: nothing done to it may reach the
/// file or folder it points to.
#[cfg(unix)]
#[tokio::test]
async fn a_link_is_read_staged_and_discarded_as_itself() {
    use std::os::unix::fs::symlink;
    if isolated("a_link_is_read_staged_and_discarded_as_itself") {
        return;
    }
    let directory = setup();
    let root = directory.path();
    let write = |name: &str, text: &str| std::fs::write(root.join(name), text).unwrap();
    let relink = |to: &str, name: &str| {
        let _ = std::fs::remove_file(root.join(name));
        symlink(to, root.join(name)).unwrap();
    };
    write("target.txt", "committed\n");
    write("other.txt", "other\n");
    std::fs::create_dir(root.join("folder")).unwrap();
    write("folder/inner.txt", "inner\n");
    relink("other.txt", "link");
    fixture_git(root, &["add", "-A"]);
    fixture_git(root, &["commit", "--quiet", "-m", "base"]);
    write("target.txt", "work in progress\n");
    relink("target.txt", "link");

    let cwd = root.to_str().unwrap();
    let diff = call("git.diff", json!({"cwd":cwd,"path":"link"}))
        .await
        .unwrap();
    let diff = diff["diff"].as_str().unwrap();
    assert!(
        diff.contains("+target.txt") && !diff.contains("work"),
        "{diff}"
    );
    call("git.stage", json!({"cwd":cwd,"path":"link"}))
        .await
        .unwrap();
    assert_eq!(
        fixture_git(root, &["diff", "--cached", "--name-only"]),
        "link"
    );
    call("git.unstage", json!({"cwd":cwd,"path":"link"}))
        .await
        .unwrap();
    // However it is spelled.
    call("git.discard", json!({"cwd":cwd,"path":"link/"}))
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_link(root.join("link")).unwrap(),
        std::path::Path::new("other.txt")
    );
    assert_eq!(
        std::fs::read_to_string(root.join("target.txt")).unwrap(),
        "work in progress\n"
    );

    // An untracked link to a folder goes, the folder stays. A file reached
    // through one is still the real file.
    relink("folder", "shortcut");
    write("folder/inner.txt", "changed\n");
    let diff = call("git.diff", json!({"cwd":cwd,"path":"shortcut/inner.txt"}))
        .await
        .unwrap();
    assert!(diff["diff"].as_str().unwrap().contains("+changed"));
    call("git.discard", json!({"cwd":cwd,"path":"shortcut"}))
        .await
        .unwrap();
    assert!(!root.join("shortcut").is_symlink());
    assert!(root.join("folder/inner.txt").exists());
}

#[tokio::test]
async fn a_staged_rename_is_compared_with_its_old_name() {
    if isolated("a_staged_rename_is_compared_with_its_old_name") {
        return;
    }
    let directory = setup();
    let root = directory.path();
    let lines: String = (0..40).map(|n| format!("line {n}\n")).collect();
    std::fs::write(root.join("old.txt"), &lines).unwrap();
    fixture_git(root, &["add", "-A"]);
    fixture_git(root, &["commit", "--quiet", "-m", "base"]);
    fixture_git(root, &["mv", "old.txt", "new.txt"]);
    std::fs::write(root.join("new.txt"), lines.replace("line 7\n", "seven\n")).unwrap();
    fixture_git(root, &["add", "-A"]);
    let diff = call(
        "git.diff",
        json!({"cwd":root,"path":"new.txt","oldPath":"old.txt","staged":true}),
    )
    .await
    .unwrap();
    let diff = diff["diff"].as_str().unwrap();
    assert!(diff.contains("rename from old.txt"), "{diff}");
    assert_eq!(diff.lines().filter(|l| l.starts_with('+')).count(), 2);
}

/// A client drops its whole connection over an answer past its frame limit.
#[tokio::test]
async fn a_huge_patch_is_cut_and_says_so() {
    if isolated("a_huge_patch_is_cut_and_says_so") {
        return;
    }
    let directory = setup();
    let root = directory.path();
    let row = "{\"name\": \"some value\"},\n";
    std::fs::write(root.join("data.json"), row.repeat(400_000)).unwrap();
    std::fs::write(root.join("small.txt"), "small\n").unwrap();
    fixture_git(root, &["add", "-A"]);
    fixture_git(root, &["commit", "--quiet", "-m", "fixtures"]);
    let hash = fixture_git(root, &["rev-parse", "HEAD"]);
    let all = call("git.commitDiff", json!({"cwd":root,"hash":hash}))
        .await
        .unwrap();
    assert_eq!(all["truncated"], true);
    assert!(all.to_string().len() < 5 * 1024 * 1024);
    assert!(
        all["diff"].as_str().unwrap().ends_with("},\n"),
        "whole lines"
    );
    let small = call(
        "git.commitDiff",
        json!({"cwd":root,"hash":hash,"path":"small.txt"}),
    )
    .await
    .unwrap();
    assert!(small.get("truncated").is_none());
}

/// A bare repository at a new temporary path.
fn bare_remote(root: &std::path::Path) -> tempfile::TempDir {
    let remote = tempfile::tempdir().unwrap();
    let template = tempfile::tempdir().unwrap();
    fixture_git(
        root,
        &[
            "init",
            "--bare",
            "--quiet",
            "--template",
            template.path().to_str().unwrap(),
            remote.path().to_str().unwrap(),
        ],
    );
    remote
}

fn tip(repo: &std::path::Path, reference: &str) -> Option<String> {
    let output = std::process::Command::new("git")
        .current_dir(repo)
        .args(["rev-parse", "--verify", "--quiet", reference])
        .output()
        .unwrap();
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

#[tokio::test]
async fn push_publishes_the_branch_under_its_own_name_never_its_upstreams() {
    if isolated("push_publishes_the_branch_under_its_own_name_never_its_upstreams") {
        return;
    }
    let directory = setup();
    let root = directory.path();
    let cwd = root.to_str().unwrap();
    std::fs::write(root.join("a.txt"), "a\n").unwrap();
    fixture_git(root, &["add", "-A"]);
    fixture_git(root, &["commit", "--quiet", "-m", "base"]);
    fixture_git(root, &["branch", "-M", "main"]);
    let origin = bare_remote(root);
    fixture_git(
        root,
        &["remote", "add", "origin", origin.path().to_str().unwrap()],
    );
    fixture_git(root, &["push", "--quiet", "origin", "main"]);
    let main = tip(origin.path(), "refs/heads/main");
    // A branch made from `origin/main` tracks `refs/heads/main`.
    fixture_git(
        root,
        &[
            "checkout",
            "--quiet",
            "--track",
            "-b",
            "feature/x",
            "origin/main",
        ],
    );
    assert_eq!(
        fixture_git(root, &["config", "branch.feature/x.merge"]),
        "refs/heads/main"
    );
    std::fs::write(root.join("b.txt"), "b\n").unwrap();
    fixture_git(root, &["add", "-A"]);
    fixture_git(root, &["commit", "--quiet", "-m", "feature"]);
    let pushed = call("git.push", json!({"cwd":cwd})).await.unwrap();
    assert_eq!(pushed["tracking"], "origin/feature/x");
    assert_eq!(
        tip(origin.path(), "refs/heads/feature/x"),
        tip(root, "HEAD"),
        "the branch is published under its own name"
    );
    assert_eq!(
        tip(origin.path(), "refs/heads/main"),
        main,
        "origin's main is untouched"
    );
    // It now tracks `origin/feature/x`, so Review counts against it.
    assert_eq!(
        fixture_git(root, &["config", "branch.feature/x.merge"]),
        "refs/heads/feature/x"
    );
    assert_eq!(
        fixture_git(root, &["config", "branch.feature/x.remote"]),
        "origin"
    );
    // Tracked already: pushed again without `-u` and without `tracking`.
    std::fs::write(root.join("b2.txt"), "b2\n").unwrap();
    fixture_git(root, &["add", "-A"]);
    fixture_git(root, &["commit", "--quiet", "-m", "again"]);
    let again = call("git.push", json!({"cwd":cwd})).await.unwrap();
    assert!(again.get("tracking").is_none(), "{again}");
    assert_eq!(
        tip(origin.path(), "refs/heads/feature/x"),
        tip(root, "HEAD")
    );

    // `branch.<b>.pushRemote` comes before the upstream's remote.
    let fork = bare_remote(root);
    fixture_git(
        root,
        &["remote", "add", "fork", fork.path().to_str().unwrap()],
    );
    fixture_git(root, &["config", "branch.feature/x.pushRemote", "fork"]);
    let on_origin = tip(origin.path(), "refs/heads/feature/x");
    std::fs::write(root.join("c.txt"), "c\n").unwrap();
    fixture_git(root, &["add", "-A"]);
    fixture_git(root, &["commit", "--quiet", "-m", "more"]);
    call("git.push", json!({"cwd":cwd})).await.unwrap();
    assert_eq!(tip(fork.path(), "refs/heads/feature/x"), tip(root, "HEAD"));
    assert_eq!(tip(origin.path(), "refs/heads/feature/x"), on_origin);
    // The upstream already names the branch: a fork push leaves it.
    assert_eq!(
        fixture_git(root, &["config", "branch.feature/x.remote"]),
        "origin"
    );
    assert_eq!(tip(origin.path(), "refs/heads/main"), main);

    // `.` (a local upstream) is passed over for `origin`; a new branch with
    // no upstream is published and tracked.
    fixture_git(root, &["config", "--unset", "branch.feature/x.pushRemote"]);
    fixture_git(
        root,
        &["checkout", "--quiet", "--track", "-b", "local", "main"],
    );
    assert_eq!(fixture_git(root, &["config", "branch.local.remote"]), ".");
    call("git.push", json!({"cwd":cwd})).await.unwrap();
    assert_eq!(tip(origin.path(), "refs/heads/local"), tip(root, "HEAD"));
    fixture_git(root, &["checkout", "--quiet", "-b", "fresh"]);
    call("git.push", json!({"cwd":cwd})).await.unwrap();
    assert_eq!(
        fixture_git(root, &["config", "branch.fresh.remote"]),
        "origin"
    );
    assert_eq!(
        fixture_git(root, &["config", "branch.fresh.merge"]),
        "refs/heads/fresh"
    );

    // A remote name that reads as an option is refused before git runs.
    let config = root.join(".git/config");
    let mut text = std::fs::read_to_string(&config).unwrap();
    text.push_str("[branch \"fresh\"]\n\tpushRemote = -oops\n");
    std::fs::write(&config, text).unwrap();
    let error = call("git.push", json!({"cwd":cwd}))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("refusing to push"), "{error}");

    // A detached HEAD is refused.
    fixture_git(root, &["checkout", "--quiet", "--detach"]);
    let error = call("git.push", json!({"cwd":cwd}))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("detached"), "{error}");
}

#[tokio::test]
async fn a_commit_or_push_of_what_was_shown_is_refused_once_the_checkout_moved() {
    if isolated("a_commit_or_push_of_what_was_shown_is_refused_once_the_checkout_moved") {
        return;
    }
    let directory = setup();
    let root = directory.path();
    let cwd = root.to_str().unwrap();
    let first = commit_file(root, "a.txt", "a\n", "base");
    fixture_git(root, &["branch", "-M", "main"]);
    let origin = bare_remote(root);
    fixture_git(
        root,
        &["remote", "add", "origin", origin.path().to_str().unwrap()],
    );
    fixture_git(root, &["checkout", "--quiet", "-b", "feature/x"]);
    std::fs::write(root.join("b.txt"), "b\n").unwrap();
    fixture_git(root, &["add", "-A"]);

    let refused = |method: &'static str, extra: serde_json::Value| async move {
        let mut params = json!({"cwd":cwd,"message":"mine"});
        for (key, value) in extra.as_object().unwrap() {
            params[key] = value.clone();
        }
        call(method, params).await.unwrap_err().to_string()
    };
    let other = json!({"branch":"main","head":first});
    let error = refused("git.commit", other.clone()).await;
    assert!(
        error.contains("feature/x is checked out now, not main")
            && error.contains("Nothing was committed"),
        "{error}"
    );
    let error = refused("git.push", other).await;
    assert!(error.contains("Nothing was pushed"), "{error}");
    assert_eq!(tip(root, "HEAD").unwrap(), first);

    // As shown: committed. What was shown before it is not HEAD any more.
    let shown = json!({"cwd":cwd,"message":"mine","branch":"feature/x","head":first});
    call("git.commit", shown.clone()).await.unwrap();
    let second = tip(root, "HEAD").unwrap();
    assert_ne!(second, first);
    std::fs::write(root.join("c.txt"), "c\n").unwrap();
    fixture_git(root, &["add", "-A"]);
    let stale = json!({"branch":"feature/x","head":first});
    for (method, not) in [
        ("git.commit", "Nothing was committed"),
        ("git.push", "Nothing was pushed"),
    ] {
        let error = refused(method, stale.clone()).await;
        assert!(
            error.contains("has moved since you looked") && error.contains(not),
            "{error}"
        );
    }
    assert_eq!(tip(root, "HEAD").unwrap(), second);
    assert_eq!(fixture_git(origin.path(), &["for-each-ref"]), "");
    // No commit is no commit, not a push of nothing over the branch.
    for method in ["git.commit", "git.push"] {
        let error = refused(method, json!({"branch":"feature/x","head":""})).await;
        assert!(error.contains("names no commit"), "{error}");
    }

    // Pushed as shown, and tracked as a push without a commit is.
    let push = json!({"cwd":cwd,"branch":"feature/x","head":second});
    let pushed = call("git.push", push.clone()).await.unwrap();
    assert_eq!(pushed["tracking"], "origin/feature/x");
    assert_eq!(tip(origin.path(), "refs/heads/feature/x").unwrap(), second);
    assert_eq!(
        fixture_git(root, &["rev-parse", "--abbrev-ref", "feature/x@{upstream}"]),
        "origin/feature/x"
    );
    let again = call("git.push", push).await.unwrap();
    assert!(again.get("tracking").is_none(), "{again}");

    // Never forced: a remote that has other commits refuses it.
    fixture_git(root, &["commit", "--quiet", "--amend", "-m", "rewritten"]);
    let head = tip(root, "HEAD").unwrap();
    let error = refused("git.push", json!({"branch":"feature/x","head":head})).await;
    assert!(error.contains("rejected"), "{error}");
    assert_eq!(tip(origin.path(), "refs/heads/feature/x").unwrap(), second);

    // On a branch without a commit, an empty `head` would delete the remote's.
    fixture_git(root, &["checkout", "--quiet", "--orphan", "fresh"]);
    fixture_git(root, &["push", "--quiet", "origin", "main:fresh"]);
    refused("git.push", json!({"head":""})).await;
    assert_eq!(tip(origin.path(), "refs/heads/fresh").unwrap(), first);
    fixture_git(root, &["checkout", "--quiet", "--force", "feature/x"]);

    // A detached checkout is on no branch.
    fixture_git(root, &["checkout", "--quiet", "--detach"]);
    let error = refused("git.commit", json!({"branch":"feature/x"})).await;
    assert!(error.contains("No branch is checked out now"), "{error}");
}

/// Write `path`, then commit everything as `subject`.
fn commit_file(root: &std::path::Path, path: &str, text: &str, subject: &str) -> String {
    let file = root.join(path);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, text).unwrap();
    fixture_git(root, &["add", "-A"]);
    fixture_git(root, &["commit", "--quiet", "-m", subject]);
    fixture_git(root, &["rev-parse", "HEAD"])
}

/// A repository whose `main` is one unpushed commit ahead of `origin/main`,
/// with the agent's branch `wks/x` started from it, as a worktree launch
/// leaves it. Returns the start.
fn agent_branch(root: &std::path::Path) -> String {
    fixture_git(root, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    commit_file(root, "base.txt", "1\n2\n3\n", "base");
    fixture_git(root, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    let start = commit_file(root, "unpushed.txt", "mine\n", "unpushed");
    fixture_git(root, &["checkout", "--quiet", "-b", "wks/x"]);
    fixture_git(root, &["config", "branch.wks/x.workspacerBase", &start]);
    start
}

/// A commit on `origin/main` made by somebody else.
fn upstream_moves(root: &std::path::Path) {
    let branch = fixture_git(root, &["symbolic-ref", "--short", "HEAD"]);
    fixture_git(root, &["checkout", "--quiet", "--detach", "origin/main"]);
    let tip = commit_file(root, "upstream.txt", "theirs\n", "upstream");
    fixture_git(root, &["update-ref", "refs/remotes/origin/main", &tip]);
    fixture_git(root, &["checkout", "--quiet", &branch]);
}

async fn branch_changes(root: &std::path::Path, base: Option<&str>) -> serde_json::Value {
    call("git.branchChanges", json!({"cwd":root,"base":base}))
        .await
        .unwrap()
}

/// `M path`, in the order reported.
fn listed(reply: &serde_json::Value) -> Vec<String> {
    let text = |v: &serde_json::Value| v.as_str().unwrap().to_owned();
    reply["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| format!("{} {}", text(&f["status"]), text(&f["path"])))
        .collect()
}

fn picked(reply: &serde_json::Value) -> (&str, Option<&str>, u64) {
    assert_eq!(reply["problem"], json!(null), "{reply}");
    let base = &reply["base"];
    (
        base["source"].as_str().unwrap(),
        base["ref"].as_str(),
        base["ahead"].as_u64().unwrap(),
    )
}

/// The table in docs/branch-review.md: the base the branch left last.
#[tokio::test]
async fn a_branch_is_compared_with_the_base_it_left_last() {
    if isolated("a_branch_is_compared_with_the_base_it_left_last") {
        return;
    }
    // One commit: not `origin/main`, which would add the user's own.
    let directory = setup();
    let root = directory.path();
    let start = agent_branch(root);
    commit_file(root, "agent.txt", "a\n", "agent");
    let reply = branch_changes(root, None).await;
    assert_eq!(picked(&reply), ("closest", Some("refs/heads/main"), 1));
    assert_eq!(listed(&reply), ["A agent.txt"]);
    assert_eq!(reply["base"]["name"], "main");
    assert_eq!(reply["base"]["commit"], json!(start));
    assert_eq!(reply["branch"], "wks/x");
    let offered: Vec<_> = reply["bases"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| (b["name"].as_str(), b["ahead"].as_u64().unwrap()))
        .collect();
    assert_eq!(
        offered,
        [(Some("origin/main"), 2), (Some("main"), 1), (None, 1)]
    );

    // Rebased onto a newer upstream: not the start, which would add theirs.
    upstream_moves(root);
    fixture_git(
        root,
        &["rebase", "--quiet", "--onto", "origin/main", &start],
    );
    let reply = branch_changes(root, None).await;
    assert_eq!(
        picked(&reply),
        ("closest", Some("refs/remotes/origin/main"), 1)
    );
    assert_eq!(listed(&reply), ["A agent.txt"]);

    // Upstream merged in instead: a tie, which the remote's branch wins.
    let directory = setup();
    let root = directory.path();
    agent_branch(root);
    commit_file(root, "agent.txt", "a\n", "agent");
    upstream_moves(root);
    fixture_git(root, &["merge", "--quiet", "-m", "merge", "origin/main"]);
    let reply = branch_changes(root, None).await;
    assert_eq!(
        picked(&reply),
        ("closest", Some("refs/remotes/origin/main"), 3)
    );
    assert_eq!(listed(&reply), ["A agent.txt", "A unpushed.txt"]);

    // Merged into the local main: nothing is left to show.
    fixture_git(root, &["checkout", "--quiet", "main"]);
    fixture_git(root, &["merge", "--quiet", "--no-ff", "-m", "in", "wks/x"]);
    fixture_git(root, &["checkout", "--quiet", "wks/x"]);
    let reply = branch_changes(root, None).await;
    assert_eq!(picked(&reply), ("closest", Some("refs/heads/main"), 0));
    assert!(listed(&reply).is_empty());
}

#[tokio::test]
async fn the_recorded_start_isolates_a_branch_made_from_another() {
    if isolated("the_recorded_start_isolates_a_branch_made_from_another") {
        return;
    }
    let directory = setup();
    let root = directory.path();
    agent_branch(root);
    // A second agent starts from the first one's branch.
    let start = commit_file(root, "first.txt", "1\n", "first");
    fixture_git(root, &["checkout", "--quiet", "-b", "wks/y"]);
    fixture_git(root, &["config", "branch.wks/y.workspacerBase", &start]);
    commit_file(root, "second.txt", "2\n", "second");
    let reply = branch_changes(root, None).await;
    assert_eq!(picked(&reply), ("start", None, 1));
    assert_eq!(reply["base"]["name"], json!(null));
    assert_eq!(listed(&reply), ["A second.txt"]);
    // The start can be asked for as it is offered, by its commit.
    let reply = branch_changes(root, Some(&start)).await;
    assert_eq!(picked(&reply), ("chosen", None, 1));

    // It follows a rename.
    fixture_git(root, &["branch", "-m", "wks/z"]);
    assert_eq!(picked(&branch_changes(root, None).await).0, "start");
    // Anything in the config that is not a whole commit hash is passed over.
    for bad in ["HEAD", "--output=x", &"0".repeat(40), &start[..12]] {
        fixture_git(root, &["config", "branch.wks/z.workspacerBase", bad]);
        assert_eq!(
            picked(&branch_changes(root, None).await),
            ("closest", Some("refs/heads/main"), 2),
            "{bad}"
        );
    }
}

#[tokio::test]
async fn a_base_is_found_on_main_a_fork_and_a_detached_head() {
    if isolated("a_base_is_found_on_main_a_fork_and_a_detached_head") {
        return;
    }
    let directory = setup();
    let root = directory.path();
    agent_branch(root);
    // On main itself: what is not pushed yet.
    fixture_git(root, &["checkout", "--quiet", "main"]);
    let reply = branch_changes(root, None).await;
    assert_eq!(
        picked(&reply),
        ("closest", Some("refs/remotes/origin/main"), 1)
    );
    assert_eq!(listed(&reply), ["A unpushed.txt"]);

    // A fork's stale main loses to the real one, whose default is `develop`.
    fixture_git(
        root,
        &["update-ref", "refs/remotes/upstream/develop", "main"],
    );
    fixture_git(
        root,
        &[
            "symbolic-ref",
            "refs/remotes/upstream/HEAD",
            "refs/remotes/upstream/develop",
        ],
    );
    fixture_git(root, &["checkout", "--quiet", "-b", "feature"]);
    fixture_git(root, &["branch", "--quiet", "-D", "main", "wks/x"]);
    commit_file(root, "f.txt", "f\n", "feature");
    let reply = branch_changes(root, None).await;
    assert_eq!(
        picked(&reply),
        ("closest", Some("refs/remotes/upstream/develop"), 1)
    );
    // Named without its remote, with it, and in full.
    for base in ["main", "origin/main", "refs/remotes/origin/main"] {
        assert_eq!(
            picked(&branch_changes(root, Some(base)).await),
            ("chosen", Some("refs/remotes/origin/main"), 2),
            "{base}"
        );
    }
    fixture_git(root, &["checkout", "--quiet", "--detach"]);
    let reply = branch_changes(root, None).await;
    assert_eq!(reply["branch"], json!(null));
    assert_eq!(listed(&reply), ["A f.txt"]);
}

#[tokio::test]
async fn no_base_to_compare_with_is_said_and_not_an_error() {
    if isolated("no_base_to_compare_with_is_said_and_not_an_error") {
        return;
    }
    let problem = |reply: &serde_json::Value| {
        assert_eq!(reply["base"], json!(null), "{reply}");
        assert_eq!(reply["files"], json!([]), "{reply}");
        reply["problem"].as_str().unwrap().to_owned()
    };
    let directory = setup();
    let root = directory.path();
    fixture_git(root, &["symbolic-ref", "HEAD", "refs/heads/topic"]);
    assert!(problem(&branch_changes(root, None).await).contains("no commits yet"));
    commit_file(root, "a.txt", "a\n", "a");
    assert!(problem(&branch_changes(root, None).await).contains("No base branch"));
    let reply = branch_changes(root, Some("topic")).await;
    assert!(problem(&reply).contains("its own base"));
    let reply = branch_changes(root, Some("gone")).await;
    assert!(problem(&reply).contains("neither on a remote nor local"));

    fixture_git(root, &["checkout", "--quiet", "--orphan", "main"]);
    commit_file(root, "b.txt", "b\n", "b");
    fixture_git(root, &["checkout", "--quiet", "topic"]);
    assert!(problem(&branch_changes(root, None).await).contains("no commit in common"));
    let reply = branch_changes(root, Some("main")).await;
    assert!(problem(&reply).contains("no commit in common"));
}

#[tokio::test]
async fn branch_files_cover_committed_staged_unstaged_and_untracked_work() {
    if isolated("branch_files_cover_committed_staged_unstaged_and_untracked_work") {
        return;
    }
    let directory = setup();
    let root = directory.path();
    fixture_git(root, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    let body: String = (1..=30).map(|n| format!("line {n}\n")).collect();
    for (path, text) in [
        ("old name.rs", body.as_str()),
        ("again.txt", "before\n"),
        ("gone.txt", "x\n"),
        ("partly.txt", "1\n2\n3\n4\n5\n6\n7\n8\n"),
        ("[a].ts", "a\n"),
        ("a.ts", "a\n"),
    ] {
        std::fs::write(root.join(path), text).unwrap();
    }
    commit_file(root, "same.txt", "same\n", "base");
    fixture_git(root, &["checkout", "--quiet", "-b", "wks/x"]);

    std::fs::create_dir(root.join("src")).unwrap();
    std::fs::rename(root.join("old name.rs"), root.join("src/né.rs")).unwrap();
    std::fs::write(root.join("src/né.rs"), format!("{body}added\n")).unwrap();
    std::fs::remove_file(root.join("again.txt")).unwrap();
    std::fs::remove_file(root.join("gone.txt")).unwrap();
    std::fs::write(root.join("image.bin"), [0u8, 1, 2, 0]).unwrap();
    std::fs::write(root.join("[a].ts"), "changed\n").unwrap();
    std::fs::write(root.join("a.ts"), "also\n").unwrap();
    let head = commit_file(root, "partly.txt", "one\n2\n3\n4\n5\n6\n7\n8\n", "agent");

    std::fs::write(root.join("partly.txt"), "one\n2\n3\n4\n5\n6\n7\neight\n").unwrap();
    std::fs::write(root.join("staged.txt"), "s\n").unwrap();
    fixture_git(root, &["add", "staged.txt"]);
    std::fs::write(root.join("again.txt"), "after\n").unwrap();
    std::fs::write(root.join("new.txt"), "n\n").unwrap();

    let sub = root.join("src");
    let reply = branch_changes(&sub, None).await;
    assert_eq!(
        listed(&reply),
        [
            "M [a].ts",
            "M a.ts",
            "M again.txt",
            "D gone.txt",
            "A image.bin",
            "? new.txt",
            "M partly.txt",
            "R src/né.rs",
            "A staged.txt",
        ]
    );
    assert_eq!(reply["head"], json!(head));
    assert_eq!(reply["truncated"], false);
    let file = |path: &str| {
        let files = reply["files"].as_array().unwrap();
        files.iter().find(|f| f["path"] == path).unwrap().clone()
    };
    assert_eq!(
        file("src/né.rs"),
        json!({"path":"src/né.rs","oldPath":"old name.rs","status":"R",
            "added":1,"deleted":0,"uncommitted":false,"untracked":false})
    );
    // Both edits, though only one of them is committed.
    assert_eq!(
        file("partly.txt"),
        json!({"path":"partly.txt","oldPath":null,"status":"M",
            "added":2,"deleted":2,"uncommitted":true,"untracked":false})
    );
    assert_eq!(file("image.bin")["added"], json!(null));
    assert_eq!(
        (
            &file("again.txt")["untracked"],
            &file("staged.txt")["uncommitted"]
        ),
        (&json!(true), &json!(true))
    );

    let diff = async |path: &str| {
        let row = file(path);
        let reply = call(
            "git.branchDiff",
            json!({"cwd":sub,"commit":reply["base"]["commit"],"path":path,
                "oldPath":row["oldPath"],"untracked":row["untracked"]}),
        );
        reply.await.unwrap()["diff"].as_str().unwrap().to_owned()
    };
    let renamed = diff("src/né.rs").await;
    assert!(renamed.contains("rename from old name.rs"), "{renamed}");
    assert!(renamed.contains("+added") && !renamed.contains("+line 1\n"));
    let partly = diff("partly.txt").await;
    assert!(partly.contains("+one") && partly.contains("+eight"));
    let again = diff("again.txt").await;
    assert!(
        again.contains("-before") && again.contains("+after"),
        "{again}"
    );
    assert!(diff("gone.txt").await.contains("-x"));
    assert!(diff("staged.txt").await.contains("+s"));
    assert!(diff("new.txt").await.contains("+n"));
    // A name with pattern characters is that file only.
    let literal = diff("[a].ts").await;
    assert!(literal.contains("+changed") && !literal.contains("+also"));
}

#[tokio::test]
async fn an_unresolved_merge_shows_its_files_as_conflicted() {
    if isolated("an_unresolved_merge_shows_its_files_as_conflicted") {
        return;
    }
    let directory = setup();
    let root = directory.path();
    fixture_git(root, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    commit_file(root, "a.txt", "a\n", "base");
    fixture_git(root, &["checkout", "--quiet", "-b", "wks/x"]);
    commit_file(root, "a.txt", "ours\n", "ours");
    fixture_git(root, &["checkout", "--quiet", "main"]);
    commit_file(root, "a.txt", "theirs\n", "theirs");
    fixture_git(root, &["checkout", "--quiet", "wks/x"]);
    let merge = std::process::Command::new("git")
        .current_dir(root)
        .args(["merge", "--quiet", "main"])
        .output()
        .unwrap();
    assert!(!merge.status.success());
    assert_eq!(listed(&branch_changes(root, None).await), ["U a.txt"]);
}

#[tokio::test]
async fn branch_reads_refuse_options_escapes_and_short_hashes() {
    if isolated("branch_reads_refuse_options_escapes_and_short_hashes") {
        return;
    }
    let directory = setup();
    let root = directory.path();
    let start = agent_branch(root);
    std::fs::write(root.join("a.txt"), "a\n").unwrap();
    for base in [
        "--output=x",
        "-x",
        "main~1",
        "HEAD@{1}",
        "ma*n",
        "refs/heads/--x",
        "a..b",
        "refs/heads/",
    ] {
        let reply = call("git.branchChanges", json!({"cwd":root,"base":base})).await;
        assert!(reply.is_err(), "{base}: {reply:?}");
    }
    for bad in [
        json!({"commit":&start[..12]}),
        json!({"commit":"HEAD"}),
        json!({"commit":"--output=x"}),
        json!({"commit":"0".repeat(40)}),
        json!({"path":""}),
        json!({"path":"../outside"}),
        json!({"path":"../outside","untracked":true}),
        json!({"path":"/etc/hostname","untracked":true}),
        json!({"oldPath":"../outside"}),
        json!({"oldpath":"a.txt"}),
        json!({"untracked":"true"}),
        json!({"path":17}),
    ] {
        let mut params = json!({"cwd":root,"commit":start,"path":"a.txt"});
        params
            .as_object_mut()
            .unwrap()
            .extend(bad.as_object().unwrap().clone());
        let reply = call("git.branchDiff", params).await;
        assert!(reply.is_err(), "{bad}: {reply:?}");
    }
    assert!(!root.join("x").exists());
    // An untracked link out of the repository is not followed.
    #[cfg(unix)]
    {
        let outside = tempfile::tempdir().unwrap();
        // Git looks for "null" in a folder it compares with /dev/null.
        for name in ["file", "null"] {
            std::fs::write(outside.path().join(name), "SECRET").unwrap();
        }
        std::os::unix::fs::symlink(outside.path().join("file"), root.join("link")).unwrap();
        std::os::unix::fs::symlink(outside.path(), root.join("folder")).unwrap();
        for method in ["git.branchDiff", "git.diff"] {
            let ask = |path: &str| {
                let mut params = json!({"cwd":root,"path":path,"untracked":true});
                if method == "git.branchDiff" {
                    params["commit"] = json!(start);
                }
                call(method, params)
            };
            // The link itself: where it points, not what is there.
            let link = ask("link").await.unwrap();
            let link = link["diff"].as_str().unwrap();
            assert!(
                link.contains("120000") && !link.contains("SECRET"),
                "{link}"
            );
            for path in ["folder", "folder/null", "folder/file"] {
                let reply = ask(path).await;
                assert!(reply.is_err(), "{method} {path}: {reply:?}");
            }
        }
    }
}

/// `git.status` counts against what was last fetched, so nothing is behind
/// until `git.fetch` looked.
#[tokio::test]
async fn a_fetch_shows_what_a_branch_is_behind_without_moving_it() {
    if isolated("a_fetch_shows_what_a_branch_is_behind_without_moving_it") {
        return;
    }
    let directory = setup();
    let root = directory.path();
    commit_file(root, "one.txt", "one\n", "base");
    fixture_git(root, &["branch", "-M", "main"]);
    let remote = bare_remote(root);
    let cwd = root.to_str().unwrap();
    let url = remote.path().to_str().unwrap();
    fixture_git(root, &["remote", "add", "origin", url]);
    fixture_git(root, &["push", "-q", "-u", "origin", "main"]);
    fixture_git(root, &["checkout", "-q", "-b", "topic"]);
    commit_file(root, "topic.txt", "topic\n", "topic");
    fixture_git(root, &["push", "-q", "-u", "origin", "topic"]);
    let other = tempfile::tempdir().unwrap();
    let theirs = other.path().join("clone");
    fixture_git(
        other.path(),
        &[
            "clone",
            "-q",
            remote.path().to_str().unwrap(),
            theirs.to_str().unwrap(),
        ],
    );
    for (key, value) in [("user.name", "F"), ("user.email", "f@example.invalid")] {
        fixture_git(&theirs, &["config", key, value]);
    }
    fixture_git(&theirs, &["checkout", "-q", "main"]);
    for n in 0..3 {
        commit_file(&theirs, "main.txt", &format!("{n}\n"), "main moves");
    }
    fixture_git(&theirs, &["push", "-q", "origin", "main"]);
    fixture_git(&theirs, &["checkout", "-q", "topic"]);
    commit_file(&theirs, "review.txt", "fix\n", "a reviewer's fix");
    fixture_git(&theirs, &["push", "-q", "origin", "topic"]);

    let before = call("git.status", json!({"cwd":cwd})).await.unwrap();
    assert_eq!(before["behind"], 0);
    assert_eq!(before["base"]["behind"], 0, "{before}");
    let head = fixture_git(root, &["rev-parse", "HEAD"]);
    let fetched = call("git.fetch", json!({"cwd":cwd})).await.unwrap();
    assert_eq!(fetched["remote"], "origin");
    assert!(fetched["error"].is_null(), "{fetched}");
    let after = call("git.status", json!({"cwd":cwd})).await.unwrap();
    assert_eq!(after["behind"], 1, "{after}");
    assert_eq!(
        after["base"],
        json!({"name":"main","remote":"origin","ahead":1,"behind":3})
    );
    assert_eq!(fixture_git(root, &["rev-parse", "HEAD"]), head);
    assert_eq!(fixture_git(root, &["status", "--porcelain"]), "");

    // Rate limited: opening Changes again asks nobody.
    let gone = remote.path().join("HEAD");
    let kept = std::fs::read(&gone).unwrap();
    std::fs::remove_file(&gone).unwrap();
    let again = call("git.fetch", json!({"cwd":cwd})).await.unwrap();
    assert!(again["error"].is_null(), "{again}");
    std::fs::write(&gone, kept).unwrap();

    // A branch deleted on the remote after its merge is no failure.
    fixture_git(&theirs, &["push", "-q", "origin", "--delete", "topic"]);
    fixture_git(root, &["checkout", "-q", "-b", "second"]);
    fixture_git(root, &["config", "branch.second.remote", "origin"]);
    fixture_git(root, &["config", "branch.second.merge", "refs/heads/topic"]);
    let merged = call("git.fetch", json!({"cwd":cwd,"refresh":true}))
        .await
        .unwrap();
    assert!(merged["error"].is_null(), "{merged}");

    // The default branch is not behind itself.
    fixture_git(root, &["checkout", "-q", "main"]);
    let main = call("git.status", json!({"cwd":cwd})).await.unwrap();
    assert!(main["base"].is_null(), "{main}");
    assert_eq!(main["behind"], 3);
}

/// Staging everything takes no unresolved conflict for resolved, and what
/// was staged with its markers is not committed.
#[tokio::test]
async fn conflicts_are_neither_staged_with_everything_nor_committed() {
    if isolated("conflicts_are_neither_staged_with_everything_nor_committed") {
        return;
    }
    let directory = setup();
    let root = directory.path();
    let cwd = root.to_str().unwrap();
    for name in ["both.txt", "done.txt", "gone.txt"] {
        std::fs::write(root.join(name), "base\n").unwrap();
    }
    commit_file(root, "kept.txt", "kept\n", "base");
    fixture_git(root, &["branch", "-M", "main"]);
    fixture_git(root, &["checkout", "-q", "-b", "topic"]);
    for name in ["both.txt", "done.txt", "gone.txt"] {
        std::fs::write(root.join(name), "topic\n").unwrap();
    }
    fixture_git(root, &["commit", "-qam", "topic"]);
    fixture_git(root, &["checkout", "-q", "main"]);
    for name in ["both.txt", "done.txt"] {
        std::fs::write(root.join(name), "main\n").unwrap();
    }
    std::fs::remove_file(root.join("gone.txt")).unwrap();
    fixture_git(root, &["commit", "-qam", "main"]);
    fixture_git(root, &["checkout", "-q", "topic"]);
    let merge = std::process::Command::new("git")
        .current_dir(root)
        .args(["merge", "-q", "main"])
        .output()
        .unwrap();
    assert!(!merge.status.success());
    std::fs::write(root.join("done.txt"), "topic and main\n").unwrap();
    std::fs::write(root.join("new.txt"), "new\n").unwrap();
    std::fs::create_dir(root.join("deep")).unwrap();
    std::fs::write(root.join("deep/a [b].txt"), "new\n").unwrap();
    std::fs::remove_file(root.join("kept.txt")).unwrap();

    let state = |status: &serde_json::Value, path: &str| {
        let files = status["files"].as_array().unwrap();
        let row = files.iter().find(|f| f["path"] == path);
        row.map(|f| f["conflict"].clone()).unwrap_or_default()
    };
    let status = call("git.status", json!({"cwd":cwd})).await.unwrap();
    assert_eq!(state(&status, "both.txt"), "markers");
    assert_eq!(state(&status, "gone.txt"), "undecided");
    assert_eq!(state(&status, "done.txt"), "resolved");
    assert!(state(&status, "new.txt").is_null());

    let staged = call("git.stage", json!({"cwd":cwd})).await.unwrap();
    assert_eq!(staged["skipped"], json!(["both.txt", "gone.txt"]));
    let status = call("git.status", json!({"cwd":cwd})).await.unwrap();
    assert_eq!(state(&status, "both.txt"), "markers", "{status}");
    assert_eq!(state(&status, "gone.txt"), "undecided");
    assert!(state(&status, "done.txt").is_null());
    let index = fixture_git(root, &["diff", "--cached", "--name-only"]);
    for path in ["new.txt", "done.txt", "deep/a [b].txt", "kept.txt"] {
        assert!(index.contains(path), "{index}");
    }

    let head = fixture_git(root, &["rev-parse", "HEAD"]);
    let refused = async |params| call("git.commit", params).await.unwrap_err().to_string();
    let error = refused(json!({"cwd":cwd,"message":"merge"})).await;
    assert!(error.contains("both.txt and gone.txt"), "{error}");

    // An agent that ran `git add -A` itself: nothing is unmerged any more.
    fixture_git(root, &["add", "-A"]);
    let error = refused(json!({"cwd":cwd,"message":"merge"})).await;
    assert!(error.contains("still in both.txt"), "{error}");
    assert!(!error.contains("gone.txt"), "{error}");
    assert_eq!(fixture_git(root, &["rev-parse", "HEAD"]), head);

    // Resolved, and a heading underlined with equals signs, are fine.
    std::fs::write(root.join("both.txt"), "Title\n=======\n").unwrap();
    call("git.stage", json!({"cwd":cwd,"path":"both.txt"}))
        .await
        .unwrap();
    call("git.commit", json!({"cwd":cwd,"message":"merge"}))
        .await
        .unwrap();
    // Markers that belong there can still be committed, deliberately.
    std::fs::write(
        root.join("fixture.txt"),
        "<<<<<<< ours\na\n=======\nb\n>>>>>>> theirs\n",
    )
    .unwrap();
    call("git.stage", json!({"cwd":cwd})).await.unwrap();
    refused(json!({"cwd":cwd,"message":"fixture"})).await;
    call(
        "git.commit",
        json!({"cwd":cwd,"message":"fixture","allowMarkers":true}),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn a_folder_that_is_gone_is_not_a_missing_git() {
    let gone = std::env::temp_dir().join("workspacer-gone-folder-fixture");
    let error = call("git.status", json!({"cwd":gone}))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("workspacer-gone-folder-fixture"), "{error}");
    assert!(!error.contains("installed"), "{error}");
}

/// "Start tracking with Git": only `.git` is added, and never over a folder
/// that is tracked already.
#[tokio::test]
async fn init_starts_tracking_a_plain_folder_and_adds_nothing_to_it() {
    if isolated("init_starts_tracking_a_plain_folder_and_adds_nothing_to_it") {
        return;
    }
    let folder = tempfile::tempdir().unwrap();
    let cwd = folder.path().to_str().unwrap();
    std::fs::write(folder.path().join("notes.txt"), "one\n").unwrap();
    let error = call("git.status", json!({"cwd":cwd})).await.unwrap_err();
    assert!(error.to_string().contains("not inside a git work tree"));

    assert_eq!(
        call("git.init", json!({"cwd":cwd})).await.unwrap()["ok"],
        true
    );
    let status = call("git.status", json!({"cwd":cwd})).await.unwrap();
    assert_eq!(status["files"][0]["path"], "notes.txt");
    assert_eq!(status["files"].as_array().unwrap().len(), 1);
    assert!(
        status.get("head").is_some_and(|head| head.is_null()),
        "no commit yet: {status}"
    );

    let inner = folder.path().join("inner");
    std::fs::create_dir(&inner).unwrap();
    for tracked in [folder.path(), &inner] {
        let error = call("git.init", json!({"cwd":tracked.to_str().unwrap()}))
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("already tracked by Git"),
            "{error}"
        );
    }
    assert!(!inner.join(".git").exists());
    // The filesystem's own root: `/`, or the drive on Windows.
    let top = folder.path().ancestors().last().unwrap().to_str().unwrap();
    let error = call("git.init", json!({"cwd":top})).await.unwrap_err();
    assert!(
        error.to_string().contains("Choose a project folder"),
        "{error}"
    );
}

/// `diff.noprefix` and `diff.mnemonicPrefix` change how a patch names its
/// files. Clients read those names, so the hub's patches never vary.
#[tokio::test]
async fn patches_name_their_files_the_same_whatever_git_is_set_to() {
    if isolated("patches_name_their_files_the_same_whatever_git_is_set_to") {
        return;
    }
    let directory = setup();
    let root = directory.path();
    let cwd = root.to_str().unwrap();
    std::fs::write(root.join("f.txt"), "one\n").unwrap();
    fixture_git(root, &["add", "-A"]);
    fixture_git(root, &["commit", "--quiet", "-m", "base"]);
    std::fs::write(root.join("f.txt"), "two\n").unwrap();
    fixture_git(root, &["commit", "--quiet", "-am", "two"]);
    let head = fixture_git(root, &["rev-parse", "HEAD"]);
    std::fs::write(root.join("f.txt"), "three\n").unwrap();
    fixture_git(root, &["add", "-A"]);
    std::fs::write(root.join("f.txt"), "four\n").unwrap();
    std::fs::write(root.join("new.txt"), "new\n").unwrap();
    for setting in ["diff.noprefix", "diff.mnemonicPrefix"] {
        fixture_git(root, &["config", setting, "true"]);
        for (method, params, path) in [
            ("git.diff", json!({"path": "f.txt"}), "f.txt"),
            (
                "git.diff",
                json!({"path": "f.txt", "staged": true}),
                "f.txt",
            ),
            (
                "git.diff",
                json!({"path": "new.txt", "untracked": true}),
                "new.txt",
            ),
            ("git.commitDiff", json!({"hash": head.trim()}), "f.txt"),
            (
                "git.branchDiff",
                json!({"commit": head.trim(), "path": "f.txt"}),
                "f.txt",
            ),
            (
                "git.branchDiff",
                json!({"commit": head.trim(), "path": "new.txt", "untracked": true}),
                "new.txt",
            ),
        ] {
            let mut params = params;
            params["cwd"] = json!(cwd);
            let answer = call(method, params).await.unwrap();
            let diff = answer["diff"].as_str().unwrap();
            let named = format!("diff --git a/{path} b/{path}\n");
            assert!(diff.starts_with(&named), "{setting} {method}: {diff}");
            assert!(diff.contains(&format!("\n+++ b/{path}\n")), "{diff}");
        }
        fixture_git(root, &["config", "--unset", setting]);
    }
}
