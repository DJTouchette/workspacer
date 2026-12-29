//! Each thing that keeps a folder from being packed.
use super::*;

async fn refused(f: &Fixture) -> MoveError {
    let error = f.pack().await.unwrap_err();
    assert!(names_in(&f.out).is_empty());
    let text = error.to_string();
    assert!(text.ends_with('.') && !text.contains("  "), "{text}");
    error
}
fn listed(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

#[tokio::test]
async fn no_repository_no_commit_and_no_shared_history() {
    let f = Fixture::new();
    let plain = f.out.with_file_name("plain");
    std::fs::create_dir(&plain).unwrap();
    let packed = pack(&plain, &[], &f.out).await;
    assert_eq!(packed, Err(MoveError::NotARepository));
    let packed = pack(&f.source.join(".git"), &[], &f.out).await;
    assert_eq!(packed, Err(MoveError::NotARepository));
    git(&plain, &["init", "-q"]);
    let packed = pack(&plain, &[], &f.out).await;
    assert_eq!(packed, Err(MoveError::NoCommit));
    let packed = pack(&f.source, &["0".repeat(40)], &f.out).await;
    assert_eq!(packed, Err(MoveError::NoSharedHistory));
    let inside = pack(&f.source, &[], &f.source.join("out")).await;
    assert!(matches!(inside, Err(MoveError::Failed(_))));
    assert!(!f.source.join("out").exists());
}

/// Two branches that conflict, `main` checked out.
fn conflicting(f: &Fixture) {
    let root = &f.source;
    git(root, &["checkout", "-qb", "side"]);
    write(root, "a.txt", "theirs\n");
    git(root, &["commit", "-qam", "theirs"]);
    git(root, &["checkout", "-q", "main"]);
    write(root, "a.txt", "ours\n");
    git(root, &["commit", "-qam", "ours"]);
}

#[tokio::test]
async fn an_unfinished_operation() {
    for (args, name) in [
        (&["merge", "side"][..], "merge"),
        (&["rebase", "side"], "rebase"),
        (&["cherry-pick", "side"], "cherry-pick"),
        (&["revert", "HEAD~1"], "revert"),
        (&["bisect", "start"], "bisect"),
    ] {
        let f = Fixture::new();
        conflicting(&f);
        if name == "revert" {
            write(&f.source, "a.txt", "later\n");
            git(&f.source, &["commit", "-qam", "later"]);
        }
        try_git(&f.source, args);
        assert_eq!(refused(&f).await, MoveError::InProgress(name.into()));
    }
    let f = Fixture::new();
    conflicting(&f);
    let patch = git(&f.source, &["format-patch", "-1", "side", "-o", "../mail"]);
    try_git(&f.source, &["am", &patch]);
    assert_eq!(refused(&f).await, MoveError::InProgress("git am".into()));
}

#[tokio::test]
async fn conflicts_without_an_operation() {
    let f = Fixture::new();
    conflicting(&f);
    write(&f.source, "a.txt", "stashed\n");
    git(&f.source, &["stash", "-q"]);
    write(&f.source, "a.txt", "in the way\n");
    git(&f.source, &["commit", "-qam", "in the way"]);
    try_git(&f.source, &["stash", "pop"]);
    assert_eq!(refused(&f).await, MoveError::Conflicts(listed(&["a.txt"])));
}

#[tokio::test]
async fn files_git_was_told_to_overlook() {
    for flag in ["--assume-unchanged", "--skip-worktree"] {
        let f = Fixture::new();
        git(&f.source, &["update-index", flag, "a.txt", "b.txt"]);
        f.pack().await.unwrap();
        write(&f.source, "a.txt", "hidden");
        let hidden = MoveError::HiddenChanges(listed(&["a.txt"]));
        assert_eq!(refused(&f).await, hidden);
    }
    let f = Fixture::new();
    git(&f.source, &["sparse-checkout", "set", "dir"]);
    f.pack().await.unwrap();
    git(
        &f.source,
        &["sparse-checkout", "set", "--no-cone", "/a.txt"],
    );
    assert_eq!(refused(&f).await, MoveError::SparseCheckout);
}

#[tokio::test]
async fn an_announced_file_that_is_gone() {
    let f = Fixture::new();
    write(&f.source, "new", "x");
    git(&f.source, &["add", "-N", "new"]);
    std::fs::remove_file(f.source.join("new")).unwrap();
    let gone = MoveError::IntentWithoutFile(listed(&["new"]));
    assert_eq!(refused(&f).await, gone);
}

#[tokio::test]
async fn a_shallow_clone_only_where_its_history_is_needed() {
    let mut f = Fixture::new();
    f.commit("two");
    f.commit("three");
    let shallow = f.out.with_file_name("shallow");
    let url = format!("file://{}", f.source.display());
    let path = shallow.to_str().unwrap();
    let ends = "core.autocrlf=false";
    git(&f.source, &["clone", "-qc", ends, "--depth=1", &url, path]);
    f.source = shallow;
    f.commit("four");
    let have = have(&f.target).await.unwrap();
    // The target has only the first commit, which the clone knows nothing of.
    let packed = pack(&f.source, &have, &f.out).await;
    assert_eq!(packed, Err(MoveError::ShallowHistory));
    git(&f.target, &["pull", "-q"]);
    f.move_it().await;
}

#[tokio::test]
async fn repositories_inside_the_folder() {
    let f = Fixture::new();
    let nested = f.source.join("vendor/lib");
    std::fs::create_dir_all(&nested).unwrap();
    git(&nested, &["init", "-q"]);
    write(&nested, "work", "would be lost");
    let expected = MoveError::NestedRepositories(listed(&["vendor/lib/"]));
    assert_eq!(refused(&f).await, expected);
    // One that is ignored is among the ignored files.
    write(&f.source, ".gitignore", "vendor/\n");
    let manifest = f.pack().await.unwrap();
    assert_eq!(manifest.not_sent.ignored.names.names, ["vendor/"]);

    // Over files the project tracks, git passes its folder by in silence.
    let f = Fixture::new();
    git(&f.source.join("dir"), &["init", "-q"]);
    let expected = MoveError::NestedRepositories(listed(&["dir"]));
    assert_eq!(refused(&f).await, expected);
}

#[tokio::test]
async fn submodules_with_work_in_them() {
    let f = Fixture::new();
    let library = f.out.with_file_name("library");
    std::fs::create_dir(&library).unwrap();
    git(&library, &["init", "-q", "-b", "main"]);
    write(&library, "lib", "x");
    git(&library, &["add", "."]);
    git(&library, &["commit", "-qm", "lib"]);
    let url = library.to_str().unwrap();
    git(&f.source, &["submodule", "--quiet", "add", url, "sub"]);
    git(&f.source, &["commit", "-qm", "submodule"]);

    // Unchanged: its commit id goes, and it is said that no more does.
    let manifest = f.pack().await.unwrap();
    assert_eq!(manifest.not_sent.submodules.names, ["sub"]);
    let arrived = f.unpack(&manifest, "move-1").await.unwrap();
    assert_eq!(git(&arrived.path, &["status", "--porcelain"]), "");
    assert!(names_in(&arrived.path.join("sub")).is_empty());

    let sub = f.source.join("sub");
    let changed = MoveError::SubmoduleChanged(listed(&["sub"]));
    write(&sub, "new", "work");
    assert_eq!(refused(&f).await, changed);
    git(&sub, &["add", "."]);
    git(&sub, &["commit", "-qm", "work"]);
    assert_eq!(refused(&f).await, changed);
    // Recorded here, and still nowhere but on this machine.
    git(&f.source, &["commit", "-qam", "newer submodule"]);
    assert_eq!(refused(&f).await, changed);
    git(&sub, &["push", "-q", "origin", "HEAD:refs/heads/work"]);
    f.pack().await.unwrap();
    // Files where a submodule was never checked out.
    git(&f.source, &["submodule", "--quiet", "deinit", "sub"]);
    f.pack().await.unwrap();
    write(&sub, "stray", "work");
    assert_eq!(refused(&f).await, changed);
}

#[cfg(unix)]
#[tokio::test]
async fn special_files_and_names_that_are_not_text() {
    use std::os::unix::{ffi::OsStrExt, net::UnixListener};
    let f = Fixture::new();
    write(&f.source, ".gitignore", "*.sock\n");
    let _ignored = UnixListener::bind(f.source.join("x.sock")).unwrap();
    f.pack().await.unwrap();
    std::fs::create_dir(f.source.join("only")).unwrap();
    let _socket = UnixListener::bind(f.source.join("only/socket")).unwrap();
    let special = MoveError::SpecialFiles(listed(&["only/socket"]));
    assert_eq!(refused(&f).await, special);

    // macOS makes no such name.
    if cfg!(target_os = "linux") {
        let f = Fixture::new();
        let name = std::ffi::OsStr::from_bytes(b"caf\xe9");
        std::fs::write(f.source.join(name), "x").unwrap();
        let packed = pack(&f.source, &[], &f.out).await;
        assert!(matches!(packed, Err(MoveError::BadPath { .. })));
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_name_another_system_takes_for_a_git_directory() {
    let f = Fixture::new();
    write(&f.source, "git~1/config", "x");
    let error = refused(&f).await;
    assert!(matches!(error, MoveError::BadPath { .. }), "{error:?}");
}

#[test]
fn a_file_that_cannot_be_read_is_named() {
    // The tests may run as root, who can read everything.
    let denied = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
    let error = MoveError::reading("secret.key", denied);
    assert!(matches!(error, MoveError::Unreadable { .. }));
    assert!(
        error
            .to_string()
            .starts_with("secret.key could not be read")
    );
    let gone = std::io::Error::from(std::io::ErrorKind::NotFound);
    assert_eq!(MoveError::reading("x", gone), MoveError::Changed);
}

#[tokio::test]
async fn more_than_the_limit() {
    let f = Fixture::new();
    write(&f.source, "large", vec![1u8; 3 * 1024 * 1024]);
    let have = have(&f.target).await.unwrap();
    let limit = 2 * 1024 * 1024;
    let packed = pack_within(&f.source, &have, &f.out, limit, &|| {}).await;
    let error = packed.unwrap_err();
    assert_eq!(
        error.to_string(),
        "There are 3 MB to send, and 2 MB is the most."
    );
}

#[tokio::test]
async fn a_pull_request_under_review() {
    use crate::services::workspace::worktrees::artifact_cleanup::WORKTREE_ALLOCATION;
    let mut f = Fixture::new();
    let linked = f.out.with_file_name("review");
    let path = linked.to_str().unwrap();
    git(&f.source, &["worktree", "add", "-q", path]);
    let own = git(&linked, &["rev-parse", "--absolute-git-dir"]);
    std::fs::write(
        Path::new(&own).join(WORKTREE_ALLOCATION),
        r#"{"review":true}"#,
    )
    .unwrap();
    f.source = linked;
    assert_eq!(refused(&f).await, MoveError::UnderReview);
}
