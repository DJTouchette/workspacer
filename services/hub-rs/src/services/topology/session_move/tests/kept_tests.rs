//! Work that git does not speak of: it is sent, refused, or said to stay.
use super::*;

/// What `git lfs` stores for a file with this content.
fn pointer(content: &str) -> String {
    use sha2::Digest;
    format!(
        "version https://git-lfs.github.com/spec/v1\noid sha256:{}\nsize {}\n",
        super::super::scan::hex(&sha2::Sha256::digest(content)),
        content.len()
    )
}
/// Record `text` as the staged content of `path`, whatever is on disk.
fn stage(root: &Path, path: &str, text: &str) {
    write(root, ".git/to-stage", text);
    let args = ["hash-object", "-w", "--no-filters", ".git/to-stage"];
    let id = git(root, &args);
    std::fs::remove_file(root.join(".git/to-stage")).unwrap();
    let entry = format!("100644,{id},{path}");
    git(root, &["update-index", "--add", "--cacheinfo", &entry]);
}

#[tokio::test]
async fn a_name_in_another_case_is_not_hidden_by_a_wrong_setting() {
    let f = Fixture::new();
    let folds = f.source.join("A.TXT").exists();
    git(&f.source, &["config", "core.ignoreCase", "true"]);
    write(&f.source, "A.TXT", "work");
    write(&f.source, "Dir/new", "work");
    let manifest = f.pack().await.unwrap();
    let sent: Vec<_> = manifest.files.iter().map(|f| f.path.as_str()).collect();
    if folds {
        assert_eq!(sent.len(), 2, "{sent:?}");
        assert!(sent.contains(&"a.txt"), "{sent:?}");
    } else {
        assert_eq!(sent, ["A.TXT", "Dir/new"]);
    }
    let arrived = f.unpack(&manifest, "move-1").await.unwrap();
    assert_eq!(std::fs::read(arrived.path.join("A.TXT")).unwrap(), b"work");
}

#[tokio::test]
async fn a_name_that_only_changes_its_case_arrives() {
    let f = Fixture::new();
    git(&f.source, &["mv", "a.txt", "A.txt"]);
    let manifest = f.pack().await.unwrap();
    assert_eq!(manifest.deleted, ["a.txt"]);
    let arrived = f.unpack(&manifest, "move-1").await.unwrap();
    f.assert_same(&arrived.path);
    assert!(names_in(&arrived.path).contains(&"A.txt".into()));
    assert!(f.unpack(&manifest, "move-1").await.unwrap().already_there);
}

/// `source` gets a submodule `sub`, which has one of its own at `inner`.
fn with_submodules(f: &Fixture) {
    let make = |name: &str| {
        let library = f.out.with_file_name(name);
        std::fs::create_dir(&library).unwrap();
        git(&library, &["init", "-q", "-b", "main"]);
        git(&library, &["config", "core.autocrlf", "false"]);
        write(&library, "lib", "x");
        git(&library, &["add", "."]);
        git(&library, &["commit", "-qm", "lib"]);
        library
    };
    let inner = make("inner-library");
    let library = make("library");
    let inner = inner.to_str().unwrap();
    git(&library, &["submodule", "--quiet", "add", inner, "inner"]);
    git(&library, &["commit", "-qm", "inner"]);
    let library = library.to_str().unwrap();
    git(&f.source, &["submodule", "--quiet", "add", library, "sub"]);
    let update = ["submodule", "--quiet", "update", "--init", "--recursive"];
    git(&f.source, &update);
    git(&f.source, &["commit", "-qm", "submodule"]);
    for sub in ["sub", "sub/inner"] {
        let sub = f.source.join(sub);
        git(&sub, &["config", "core.autocrlf", "false"]);
        // The clone was made with the settings of whoever runs the tests.
        for name in ["lib", ".gitmodules"] {
            let _ = std::fs::remove_file(sub.join(name));
        }
        git(&sub, &["checkout", "-q", "--", "."]);
    }
}

#[tokio::test]
async fn changes_a_submodule_was_told_to_overlook() {
    for flag in ["--assume-unchanged", "--skip-worktree"] {
        for sub in ["sub", "sub/inner"] {
            let f = Fixture::new();
            with_submodules(&f);
            let folder = f.source.join(sub);
            git(&folder, &["update-index", flag, "lib"]);
            f.pack().await.unwrap();
            write(&folder, "lib", "hidden work");
            let changed = MoveError::SubmoduleChanged(vec![sub.into()]);
            assert_eq!(f.pack().await, Err(changed));
        }
    }
}

#[tokio::test]
async fn a_submodule_fetched_without_its_history_is_no_change() {
    let f = Fixture::new();
    with_submodules(&f);
    let library = f.out.with_file_name("library");
    git(&library, &["commit", "-qm", "later", "--allow-empty"]);
    git(&f.source, &["submodule", "--quiet", "deinit", "-f", "sub"]);
    std::fs::remove_dir_all(f.source.join(".git/modules/sub")).unwrap();
    let url = format!("file://{}", library.display());
    git(
        &f.source,
        &["config", "-f", ".gitmodules", "submodule.sub.url", &url],
    );
    let update = ["submodule", "--quiet", "update", "--init", "--depth", "1"];
    git(&f.source, &update);
    let sub = f.source.join("sub");
    let remote = ["branch", "-r", "--contains", "HEAD"];
    assert_eq!(git(&sub, &remote), "");
    let manifest = f.pack().await.unwrap();
    assert_eq!(manifest.not_sent.submodules_unproven.count, 0);

    git(&sub, &["commit", "-qm", "work", "--allow-empty"]);
    git(&f.source, &["add", "sub"]);
    let changed = MoveError::SubmoduleChanged(vec!["sub".into()]);
    assert_eq!(f.pack().await, Err(changed));
}

#[tokio::test]
async fn submodules_whose_commit_only_a_tag_has_are_said() {
    let f = Fixture::new();
    with_submodules(&f);
    let sub = f.source.join("sub");
    let inner = sub.join("inner");
    git(&inner, &["commit", "-qm", "release", "--allow-empty"]);
    git(&sub, &["commit", "-qam", "release"]);
    git(&f.source, &["commit", "-qam", "release"]);
    git(&sub, &["tag", "v1"]);
    let changed = MoveError::SubmoduleChanged(vec!["sub/inner".into()]);
    assert_eq!(f.pack().await, Err(changed));
    git(&inner, &["tag", "-am", "one", "v1"]);
    let manifest = f.pack().await.unwrap();
    let unproven = &manifest.not_sent.submodules_unproven;
    assert_eq!(unproven.names, ["sub", "sub/inner"]);
    f.unpack(&manifest, "move-1").await.unwrap();
}

/// Where the disk lists other names than git does, as macOS may.
#[tokio::test]
async fn an_ignored_folder_with_an_accent_is_ignored() {
    let f = Fixture::new();
    write(&f.source, ".gitignore", "caf*/\n");
    write(&f.source, "cafe\u{301}/file", "x");
    let nested = f.source.join("cafe\u{301}/nested");
    std::fs::create_dir(&nested).unwrap();
    git(&nested, &["init", "-q"]);
    let manifest = f.pack().await.unwrap();
    assert_eq!(manifest.not_sent.ignored.names.count, 1);
}

#[tokio::test]
async fn a_partial_clone_that_lacks_what_is_sent() {
    let mut f = Fixture::new();
    git(&f.source, &["config", "uploadpack.allowFilter", "true"]);
    f.commit("more");
    write(&f.source, "more", "later");
    git(&f.source, &["commit", "-qam", "later"]);
    let partial = f.out.with_file_name("partial");
    let url = format!("file://{}", f.source.display());
    let path = partial.to_str().unwrap();
    git(
        &f.source,
        &["clone", "-q", "--filter=blob:none", &url, path],
    );
    f.source = partial;
    assert_eq!(f.pack().await, Err(MoveError::PartialSource));
    // Or git goes on in the background after the fetch.
    git(&f.source, &["config", "maintenance.auto", "false"]);
    // What the error says to do is enough, where this git can do it.
    if try_git(&f.source, &["fetch", "-q", "--refetch", "--no-filter"]).0 {
        f.pack().await.unwrap();
    }
}

#[tokio::test]
async fn no_filter_of_a_submodule_runs_and_its_lfs_files_are_no_change() {
    let f = Fixture::new();
    with_submodules(&f);
    let sub = f.source.join("sub");
    let ran = f.out.with_file_name("ran");
    let run = format!("touch '{}'; cat", ran.to_str().unwrap().replace('\\', "/"));
    write(
        &sub,
        ".gitattributes",
        "*.big filter=lfs -text\n*.odd filter=odd\n*.crlf text eol=crlf\n",
    );
    write(&sub, "file.crlf", "one\r\n");
    write(&sub, "file.odd", "as it is on disk");
    // Git trusts no time as late as that of its index.
    let old = SystemTime::now() - std::time::Duration::from_secs(3600);
    let odd = std::fs::File::options()
        .write(true)
        .open(sub.join("file.odd"));
    odd.unwrap().set_modified(old).unwrap();
    git(&sub, &["config", "filter.odd.clean", "tr a-z A-Z"]);
    git(&sub, &["add", "."]);
    let own = git(&sub, &["rev-parse", "--absolute-git-dir"]);
    let text = Path::new(&own).join("pointer");
    std::fs::write(&text, pointer("large")).unwrap();
    let args = ["hash-object", "-w", "--no-filters", text.to_str().unwrap()];
    let entry = format!("100644,{},file.big", git(&sub, &args));
    git(&sub, &["update-index", "--add", "--cacheinfo", &entry]);
    git(&sub, &["commit", "-qm", "stored"]);
    git(&sub, &["push", "-q", "origin", "HEAD:refs/heads/more"]);
    write(&sub, "file.big", "large");
    for driver in ["lfs", "odd"] {
        for part in ["clean", "smudge", "process"] {
            git(&sub, &["config", &format!("filter.{driver}.{part}"), &run]);
        }
    }
    git(&f.source, &["commit", "-qam", "newer submodule"]);
    let _ = std::fs::remove_file(&ran);
    f.pack().await.unwrap();
    assert!(!ran.exists());

    let changed = Err(MoveError::SubmoduleChanged(vec!["sub".into()]));
    write(&sub, "file.big", "other");
    assert_eq!(f.pack().await, changed);
    write(&sub, "file.big", "large");
    f.pack().await.unwrap();
    write(&sub, "file.odd", "something else");
    assert_eq!(f.pack().await, changed);
    assert!(!ran.exists());
}

#[tokio::test]
async fn lfs_contents_that_are_not_on_disk_are_said() {
    let lfs = |manifest: &Manifest| {
        let left = &manifest.not_sent;
        assert!(!left.lfs_unchecked);
        assert_eq!(
            left.lfs_contents.count as usize,
            left.lfs_contents.names.len()
        );
        (left.lfs_files, left.lfs_contents.names.clone())
    };
    let f = Fixture::new();
    let root = &f.source;
    write(root, ".gitattributes", "*.big filter=lfs -text\n");
    // Committed and on disk: all of it is sent.
    stage(root, "kept.big", &pointer("kept"));
    git(root, &["add", ".gitattributes"]);
    git(root, &["commit", "-qm", "kept"]);
    write(root, "kept.big", "kept");
    assert_eq!(lfs(&f.pack().await.unwrap()), (1, vec![]));

    // Staged, then edited.
    write(root, "kept.big", "edited");
    let one = vec!["kept.big".to_owned()];
    assert_eq!(lfs(&f.pack().await.unwrap()), (1, one));
    write(root, "kept.big", "kept");

    // In the last commit, and gone from the disk.
    stage(root, "gone.big", &pointer("gone"));
    git(root, &["commit", "-qm", "gone"]);
    let one = vec!["gone.big".to_owned()];
    assert_eq!(lfs(&f.pack().await.unwrap()), (2, one.clone()));

    // In an older commit that is sent.
    git(root, &["rm", "-q", "--cached", "gone.big"]);
    git(root, &["commit", "-qm", "no more"]);
    assert_eq!(lfs(&f.pack().await.unwrap()), (2, one));
    // Once the other side has those commits, they are not sent.
    git(&f.target, &["pull", "-q"]);
    assert_eq!(lfs(&f.pack().await.unwrap()), (1, vec![]));
}

#[tokio::test]
async fn a_look_for_lfs_pointers_ends() {
    use super::super::{lfs::lfs_within, pack::Sending, scan};
    let f = Fixture::new();
    let repo = scan::Repo::open(&f.source).await.unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let scan = scan::scan(&repo, scratch.path(), scan::Reading::Original);
    let scan = scan.await.unwrap();
    for (limit, unchecked) in [(3, true), (4, false)] {
        let found = lfs_within(&repo, &scan, &Sending::default(), limit).await;
        assert_eq!(found.unwrap().unchecked, unchecked);
    }
}

#[tokio::test]
async fn tags_of_sent_commits_are_said() {
    let f = Fixture::new();
    git(&f.source, &["tag", "known"]);
    f.commit("one");
    git(&f.source, &["tag", "plain"]);
    f.commit("two");
    git(&f.source, &["tag", "-am", "annotated", "v1/two"]);
    let manifest = f.pack().await.unwrap();
    assert_eq!(manifest.not_sent.tags.names, ["plain", "v1/two"]);
}

#[tokio::test]
async fn a_split_index_is_only_read() {
    let f = Fixture::new();
    let root = &f.source;
    write(root, "staged", "x");
    git(root, &["update-index", "--split-index"]);
    git(root, &["add", "staged"]);
    write(root, "announced", "x");
    git(root, &["add", "-N", "announced"]);
    git(root, &["update-index", "--assume-unchanged", "b.txt"]);
    let shared = |name: &String| name.starts_with("sharedindex.");
    let shared: Vec<_> = names_in(&root.join(".git"))
        .into_iter()
        .filter(shared)
        .collect();
    assert!(!shared.is_empty());
    let old = SystemTime::now() - std::time::Duration::from_secs(3600);
    for name in shared {
        let file = root.join(".git").join(name);
        let file = std::fs::File::options().write(true).open(file).unwrap();
        file.set_modified(old).unwrap();
    }
    let manifest = f.pack().await.unwrap();
    assert_eq!(manifest.intent_to_add, ["announced"]);
    assert_eq!(manifest.not_sent.unmarked_files, 1);
    let arrived = f.unpack(&manifest, "move-1").await.unwrap();
    assert_eq!(files(&arrived.path, root), files(root, root));
}
