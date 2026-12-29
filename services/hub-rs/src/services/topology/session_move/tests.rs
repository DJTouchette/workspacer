use super::{pack::pack_within, unpack::unpack_with, *};
use crate::services::platform::paths;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
    time::SystemTime,
};

mod kept_tests;
mod refuse_tests;
mod untrusted_tests;

/// Git's exact answer, and whether it succeeded.
fn try_git(cwd: &Path, args: &[&str]) -> (bool, String) {
    let out = std::process::Command::new("git")
        .current_dir(cwd)
        .args(["-c", "user.name=T", "-c", "user.email=t@example.test"])
        .args(["-c", "commit.gpgsign=false"])
        .args(["-c", "protocol.file.allow=always"])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(args)
        .output()
        .unwrap();
    let text = if out.status.success() {
        out.stdout
    } else {
        out.stderr
    };
    (
        out.status.success(),
        String::from_utf8_lossy(&text).into_owned(),
    )
}
fn git(cwd: &Path, args: &[&str]) -> String {
    let (ok, text) = try_git(cwd, args);
    assert!(ok, "{args:?}: {text}");
    text.trim_end().to_owned()
}
fn write(root: &Path, path: &str, content: impl AsRef<[u8]>) {
    let file = root.join(path);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, content).unwrap();
}

/// A project on two machines: `source`, and `target`, a clone of it.
struct Fixture {
    _dir: tempfile::TempDir,
    source: PathBuf,
    target: PathBuf,
    trees: PathBuf,
    out: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        Self::with(&[])
    }
    fn with(init: &[&str]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let base = PathBuf::from(paths::git_argument(&base).unwrap());
        let source = base.join("project");
        std::fs::create_dir(&source).unwrap();
        git(&source, &[&["init", "-q", "-b", "main"], init].concat());
        git(&source, &["config", "core.autocrlf", "false"]);
        for name in ["a.txt", "b.txt", "dir/c.txt", "dir/d.txt"] {
            write(&source, name, format!("{name} one\n"));
        }
        git(&source, &["add", "."]);
        git(&source, &["commit", "-qm", "first"]);
        std::fs::create_dir(base.join("other")).unwrap();
        git(
            &base,
            &[
                "clone",
                "-qc",
                "core.autocrlf=false",
                "project",
                "other/project",
            ],
        );
        Self {
            source,
            target: base.join("other/project"),
            trees: base.join("trees"),
            out: base.join("out"),
            _dir: dir,
        }
    }
    fn commit(&self, name: &str) -> String {
        write(&self.source, name, name);
        git(&self.source, &["add", name]);
        git(&self.source, &["commit", "-qm", name]);
        git(&self.source, &["rev-parse", "HEAD"])
    }
    /// Pack as the two hubs would, and check that the original was only read.
    async fn pack(&self) -> Result<Manifest> {
        let have = have(&self.target).await.unwrap();
        let before = everything(&self.source);
        let packed = pack(&self.source, &have, &self.out).await;
        assert_eq!(everything(&self.source), before, "the original changed");
        if let Ok(manifest) = &packed {
            assert_eq!(names_in(&self.out), [DATA_FILE]);
            // As it travels.
            let text = serde_json::to_string(manifest).unwrap();
            assert_eq!(&serde_json::from_str::<Manifest>(&text).unwrap(), manifest);
        }
        packed
    }
    async fn unpack(&self, manifest: &Manifest, id: &str) -> Result<Unpacked> {
        unpack(&self.target, manifest, &self.out, id, &self.trees).await
    }
    /// Move the work and compare the two worktrees by looking at both.
    async fn move_it(&self) -> (Manifest, Unpacked) {
        let manifest = self.pack().await.unwrap();
        // Git's folders get new names in them, its files do not change.
        let main = || {
            let mut main = everything_but(&self.target, &["workspacer-moves", "worktrees"]);
            main.retain(|path, _| !self.target.join(path).is_dir());
            main
        };
        let before = main();
        let arrived = self.unpack(&manifest, "move-1").await.unwrap();
        let mut after = main();
        after.retain(|path, _| before.contains_key(path));
        assert_eq!(after, before, "the target's own checkout changed");
        self.assert_same(&arrived.path);
        assert_eq!(arrived.digest, manifest.digest);
        assert_eq!(
            fingerprint(&self.source).await.unwrap().digest,
            manifest.digest
        );
        (manifest, arrived)
    }
    fn assert_same(&self, copy: &Path) {
        assert_eq!(files(copy, &self.source), files(&self.source, &self.source));
        for args in [
            &["rev-parse", "HEAD"][..],
            &["ls-files", "--stage"],
            &["status", "--porcelain", "-uall"],
            &["diff", "--cached", "--raw", "--no-abbrev"],
        ] {
            assert_eq!(git(copy, args), git(&self.source, args), "{args:?}");
        }
        assert_eq!(git(copy, &["fsck", "--no-dangling"]), "");
    }
    /// Nothing of a move is left on the target.
    fn assert_untouched(&self) {
        assert_eq!(git(&self.target, &["branch", "--list", "wks/*"]), "");
        let trees = git(&self.target, &["worktree", "list"]);
        assert_eq!(trees.lines().count(), 1, "{trees}");
        let moves = names_in(&self.target.join(".git/workspacer-moves"));
        assert!(moves.iter().all(|name| name == "lock"), "{moves:?}");
        assert!(names_in(&self.trees.join("project")).is_empty());
    }
}

fn names_in(folder: &Path) -> Vec<String> {
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    entries
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect()
}

type Seen = BTreeMap<String, (Vec<u8>, Option<SystemTime>, u32)>;
/// Every file, link and folder below `root`, the Git directory included, with
/// its bytes, time and mode. A lock file made for a moment shows in a folder's
/// time.
fn everything(root: &Path) -> Seen {
    everything_but(root, &[])
}
fn everything_but(root: &Path, skipped: &[&str]) -> Seen {
    let mut seen = Seen::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(path) = pending.pop() {
        let full = root.join(&path);
        let metadata = std::fs::symlink_metadata(&full).unwrap();
        let mut content = Vec::new();
        if metadata.is_dir() {
            for name in names_in(&full) {
                if !skipped.contains(&name.as_str()) {
                    pending.push(path.join(name));
                }
            }
        } else if metadata.is_symlink() {
            content = std::fs::read_link(&full)
                .unwrap()
                .into_os_string()
                .into_encoded_bytes();
        } else if metadata.is_file() {
            content = std::fs::read(&full).unwrap();
        }
        #[cfg(unix)]
        let mode = std::os::unix::fs::MetadataExt::mode(&metadata);
        #[cfg(not(unix))]
        let mode = 0;
        let name = path.to_str().unwrap().replace('\\', "/");
        seen.insert(name, (content, metadata.modified().ok(), mode));
    }
    seen
}
/// The files a person sees in `root`: bytes and modes, without those that
/// `original` ignores.
fn files(root: &Path, original: &Path) -> BTreeMap<String, (Vec<u8>, u32)> {
    let ignored = git(original, &["ls-files", "-oi", "--exclude-standard"]);
    let ignored: Vec<_> = ignored.lines().collect();
    everything_but(root, &[".git"])
        .into_iter()
        .filter(|(name, _)| !root.join(name).is_dir() || root.join(name).is_symlink())
        .filter(|(name, _)| !ignored.contains(&name.as_str()))
        .map(|(name, (content, _, mode))| (name, (content, mode)))
        .collect()
}

#[tokio::test]
async fn every_kind_of_change_arrives_as_it_was() {
    let f = Fixture::new();
    f.commit("unpushed one.txt");
    f.commit("unpushed two.txt");
    let root = &f.source;
    // Staged, then changed again.
    write(root, "a.txt", "staged\n");
    git(root, &["add", "a.txt"]);
    write(root, "a.txt", "and changed again\n");
    std::fs::remove_file(root.join("b.txt")).unwrap();
    git(root, &["mv", "dir/c.txt", "moved.txt"]);
    git(root, &["rm", "-q", "--cached", "dir/d.txt"]);
    write(root, "new/binary", [0u8, 159, 146, 150, 13, 10, 0]);
    write(root, "empty", "");
    write(root, "ünï cødé/ sp ace .txt", "x");
    write(root, "staged then gone", "in the index only");
    git(root, &["add", "staged then gone"]);
    std::fs::remove_file(root.join("staged then gone")).unwrap();
    write(root, "announced", "later");
    git(root, &["add", "-N", "announced"]);

    let (manifest, arrived) = f.move_it().await;

    assert_eq!(git(&arrived.path, &["show", ":a.txt"]), "staged");
    assert_eq!(
        git(&arrived.path, &["show", ":staged then gone"]),
        "in the index only"
    );
    assert_eq!(manifest.commits, 2);
    assert_eq!(manifest.deleted, ["b.txt", "dir/c.txt"]);
    assert_eq!(manifest.intent_to_add, ["announced"]);
    assert_eq!(arrived.branch, "wks/main");
    let place = paths::canonicalize(&f.trees.join("project/main"));
    assert_eq!(arrived.path, place.unwrap());
    assert!(!arrived.already_there);
}

#[cfg(unix)]
#[tokio::test]
async fn names_links_and_executable_bits_arrive() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let f = Fixture::new();
    let root = &f.source;
    let executable = |path: &str| {
        std::fs::set_permissions(root.join(path), PermissionsExt::from_mode(0o755)).unwrap();
    };
    executable("a.txt");
    write(root, "run.sh", "#!/bin/sh\n");
    executable("run.sh");
    write(root, "line\nbreak\r", "x");
    write(root, "\"quoted\\", "y");
    symlink("dir", root.join("to a folder")).unwrap();
    symlink("/nowhere/at all", root.join("dangling")).unwrap();
    symlink("a.txt", root.join("staged link")).unwrap();
    git(root, &["add", "staged link"]);
    std::fs::remove_file(root.join("b.txt")).unwrap();
    symlink("a.txt", root.join("b.txt")).unwrap();
    // A folder that became a link to a copy of itself: git takes the files
    // in it for deleted.
    std::fs::rename(root.join("dir"), root.join("elsewhere")).unwrap();
    symlink("elsewhere", root.join("dir")).unwrap();
    let (manifest, _) = f.move_it().await;
    assert_eq!(manifest.deleted, ["dir/c.txt", "dir/d.txt"]);
}

#[tokio::test]
async fn an_unchanged_folder_and_an_emptied_one_arrive() {
    let f = Fixture::new();
    let (manifest, _) = f.move_it().await;
    assert_eq!((manifest.commits, manifest.files.len()), (0, 0));

    let f = Fixture::new();
    git(&f.source, &["rm", "-rq", "."]);
    let (manifest, _) = f.move_it().await;
    assert_eq!(manifest.deleted.len(), 4);
}

#[tokio::test]
async fn a_file_became_a_folder_and_a_folder_a_file() {
    let f = Fixture::new();
    std::fs::remove_file(f.source.join("a.txt")).unwrap();
    write(&f.source, "a.txt/inside", "x");
    std::fs::remove_dir_all(f.source.join("dir")).unwrap();
    write(&f.source, "dir", "y");
    f.move_it().await;
}

#[tokio::test]
async fn line_endings_and_filters_do_not_change_a_byte() {
    let f = Fixture::new();
    let root = &f.source;
    write(
        root,
        ".gitattributes",
        "*.crlf text eol=crlf\n*.up filter=up\n",
    );
    git(root, &["config", "filter.up.clean", "tr a-z A-Z"]);
    git(root, &["config", "filter.up.smudge", "tr A-Z a-z"]);
    git(root, &["config", "filter.up.required", "true"]);
    write(root, "same.crlf", "one\r\ntwo\r\n");
    write(root, "edited.crlf", "one\r\n");
    write(root, "x.up", "small");
    git(root, &["add", "."]);
    git(root, &["commit", "-qm", "converted"]);
    write(root, "edited.crlf", "mixed\r\nendings\n");
    let (manifest, arrived) = {
        // The target has no such filter, so git says something else there.
        let manifest = f.pack().await.unwrap();
        let arrived = f.unpack(&manifest, "move-1").await.unwrap();
        assert_eq!(files(&arrived.path, root), files(root, root));
        (manifest, arrived)
    };
    assert_eq!(arrived.digest, manifest.digest);
    assert_eq!(git(&arrived.path, &["show", "HEAD:x.up"]), "SMALL");
    assert_eq!(std::fs::read(arrived.path.join("x.up")).unwrap(), b"small");
}

#[tokio::test]
async fn autocrlf_of_one_machine_changes_nothing_on_the_other() {
    // Source with autocrlf: an unchanged file is not a change, an edited one
    // goes as it is.
    let f = Fixture::new();
    git(&f.source, &["config", "core.autocrlf", "true"]);
    write(&f.source, "a.txt", "a.txt one\r\n");
    write(&f.source, "b.txt", "edited\r\n");
    let manifest = f.pack().await.unwrap();
    assert_eq!(manifest.not_sent.line_endings, 1);
    let arrived = f.unpack(&manifest, "move-1").await.unwrap();
    let read = |name: &str| std::fs::read(arrived.path.join(name)).unwrap();
    assert_eq!(read("a.txt"), b"a.txt one\n");
    assert_eq!(read("b.txt"), b"edited\r\n");
    assert_eq!(git(&arrived.path, &["status", "--porcelain"]), " M b.txt");

    // Target with autocrlf: the files arrive as they were.
    let f = Fixture::new();
    git(&f.target, &["config", "core.autocrlf", "true"]);
    write(&f.source, "b.txt", "edited\n");
    let manifest = f.pack().await.unwrap();
    let arrived = f.unpack(&manifest, "move-1").await.unwrap();
    assert_eq!(files(&arrived.path, &f.source), files(&f.source, &f.source));
}

#[tokio::test]
async fn a_detached_head_and_a_named_branch_get_free_names() {
    let f = Fixture::new();
    git(&f.source, &["checkout", "-q", "--detach"]);
    let (manifest, arrived) = f.move_it().await;
    assert_eq!(manifest.branch, None);
    let short = &manifest.head[..12];
    assert_eq!(arrived.branch, format!("wks/detached-{short}"));

    let f = Fixture::new();
    git(&f.source, &["checkout", "-qb", "wks/Fix"]);
    git(&f.target, &["branch", "wks/fix"]);
    let kept = git(&f.target, &["rev-parse", "wks/fix"]);
    f.commit("more");
    let (_, arrived) = f.move_it().await;
    assert!(arrived.branch.starts_with("wks/fix-"), "{arrived:?}");
    assert_eq!(git(&f.target, &["rev-parse", "wks/fix"]), kept);

    // Folder parts of a branch's name are not folders here.
    let f = Fixture::new();
    git(&f.source, &["checkout", "-qb", "x/y.z"]);
    let (_, arrived) = f.move_it().await;
    assert_eq!(arrived.branch, "wks/x-y.z");
}

#[tokio::test]
async fn a_branch_in_the_way_gives_the_new_one_another_name() {
    let f = Fixture::new();
    git(&f.target, &["branch", "wks/Main/sub"]);
    let (_, arrived) = f.move_it().await;
    assert!(arrived.branch.starts_with("wks/main-"), "{arrived:?}");

    // Nothing can be below a branch that is called `wks`.
    let f = Fixture::new();
    git(&f.target, &["branch", "wks"]);
    let (_, arrived) = f.move_it().await;
    assert_eq!(arrived.branch, "wks-main");
}

#[tokio::test]
async fn a_linked_worktree_and_a_subfolder_are_packed() {
    let mut f = Fixture::new();
    let linked = f.source.parent().unwrap().join("linked");
    let path = linked.to_str().unwrap();
    git(&f.source, &["worktree", "add", "-qb", "side", path]);
    write(&linked, "dir/new", "x");
    f.source = linked;
    let (manifest, _) = f.move_it().await;
    assert_eq!(manifest.branch.as_deref(), Some("side"));
    assert_eq!(manifest.not_sent.branches.names, ["main"]);
    let have = have(&f.target).await.unwrap();
    let inside = pack(&f.source.join("dir"), &have, &f.out).await.unwrap();
    assert_eq!(inside.subfolder, "dir");
    assert_eq!(inside.digest, manifest.digest);
    let arrived = f.unpack(&inside, "move-2").await.unwrap();
    assert_eq!(arrived.folder, arrived.path.join("dir"));
    assert!(!arrived.subfolder_missing);
    let again = f.unpack(&inside, "move-2").await.unwrap();
    assert_eq!(again.folder, arrived.folder);
}

#[tokio::test]
async fn a_subfolder_that_does_not_arrive_is_said() {
    let f = Fixture::new();
    std::fs::create_dir(f.source.join("hollow")).unwrap();
    let have = have(&f.target).await.unwrap();
    let packed = pack(&f.source.join("hollow"), &have, &f.out).await;
    let mut manifest = packed.unwrap();
    assert_eq!(manifest.subfolder, "hollow");
    let arrived = f.unpack(&manifest, "move-1").await.unwrap();
    assert!(arrived.subfolder_missing);
    assert_eq!(arrived.folder, arrived.path);
    // A file is no folder either.
    manifest.subfolder = "a.txt".into();
    let arrived = f.unpack(&manifest, "move-2").await.unwrap();
    assert!(arrived.subfolder_missing);
}

#[cfg(unix)]
#[tokio::test]
async fn files_only_their_owner_can_use_stay_so() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let f = Fixture::new();
    let mode = |path: &Path| std::fs::symlink_metadata(path).unwrap().mode() & 0o777;
    let set = |path: &str, mode: u32| {
        std::fs::set_permissions(f.source.join(path), PermissionsExt::from_mode(mode)).unwrap();
    };
    write(&f.source, "secret", "key");
    write(&f.source, "run", "#!/bin/sh\n");
    write(
        &f.source,
        "large",
        vec![1; super::git::IN_MEMORY as usize + 1],
    );
    write(&f.source, "closed/in/open", "x");
    write(&f.source, "plain", "x");
    for (path, mode) in [
        ("secret", 0o600),
        ("run", 0o700),
        ("large", 0o600),
        ("closed", 0o700),
        // As the last commit has it.
        ("a.txt", 0o600),
    ] {
        set(path, mode);
    }
    let manifest = f.pack().await.unwrap();
    assert_eq!(
        manifest.private,
        ["a.txt", "closed", "large", "run", "secret"]
    );
    let seen = std::sync::Mutex::new(Vec::new());
    let look = |tree: &Path| {
        for path in [
            "secret",
            "run",
            "large",
            "a.txt",
            "closed",
            "closed/in/open",
        ] {
            seen.lock().unwrap().push(mode(&tree.join(path)));
        }
        Ok(())
    };
    let unpacked = unpack_with(&f.target, &manifest, &f.out, "move-1", &f.trees, &look).await;
    let arrived = unpacked.unwrap();
    let expected = [0o600, 0o700, 0o600, 0o600, 0o700, 0o600];
    assert_eq!(*seen.lock().unwrap(), expected);
    assert_eq!(
        mode(&arrived.path.join("plain")),
        mode(&f.source.join("plain"))
    );
    // Nor can others read the objects they came in.
    let packs = f.target.join(".git/objects/pack");
    let name = names_in(&packs).into_iter().find(|n| n.ends_with(".pack"));
    assert_eq!(mode(&packs.join(name.unwrap())) & 0o077, 0);

    set("", 0o700);
    let manifest = f.pack().await.unwrap();
    assert_eq!(manifest.private, ["."]);
    let arrived = f.unpack(&manifest, "move-2").await.unwrap();
    assert_eq!(mode(&arrived.path), 0o700);
    assert_eq!(mode(&arrived.path.join("plain")), 0o600);
}

#[tokio::test]
async fn only_what_the_target_lacks_is_sent() {
    let f = Fixture::new();
    write(&f.source, "big", vec![7u8; 100]);
    let noise: Vec<u8> = (0..400_000u32)
        .map(|n| (n.wrapping_mul(2_654_435_761) >> 13) as u8)
        .collect();
    write(&f.source, "noise", noise);
    git(&f.source, &["add", "."]);
    git(&f.source, &["commit", "-qm", "noise"]);
    git(&f.target, &["pull", "-q"]);
    // The target went on without the source.
    write(&f.target, "theirs", "x");
    git(&f.target, &["add", "."]);
    git(&f.target, &["commit", "-qm", "theirs"]);
    write(&f.source, "small", "x");
    let (manifest, _) = f.move_it().await;
    assert_eq!(manifest.commits, 0);
    assert!(manifest.data.size < 2_000, "{:?}", manifest.data);
}

#[tokio::test]
async fn have_reaches_back_past_what_only_the_target_knows() {
    let f = Fixture::new();
    let ids = have(&f.target).await.unwrap();
    assert_eq!(ids, [git(&f.source, &["rev-parse", "HEAD"])]);
    let ours = f.commit("ours");
    let asked = [
        ids[0].clone(),
        "0".repeat(40),
        "--all".into(),
        "HEAD".into(),
        ours.clone(),
        git(&f.source, &["rev-parse", "HEAD^{tree}"]),
    ];
    assert_eq!(
        known(&f.source, &asked).await.unwrap(),
        [ids[0].clone(), ours]
    );

    let empty = f.out.with_file_name("empty");
    std::fs::create_dir(&empty).unwrap();
    git(&empty, &["init", "-q"]);
    assert!(have(&empty).await.unwrap().is_empty());
}

#[tokio::test]
async fn what_stays_behind_is_said() {
    let f = Fixture::new();
    let root = &f.source;
    write(root, "a.txt", "stashed");
    git(root, &["stash", "-q"]);
    write(root, "b.txt", "stashed too");
    git(root, &["stash", "-q"]);
    git(root, &["branch", "other"]);
    write(
        root,
        ".gitignore",
        "node_modules/\n*.log\n.gitattributes.bak\n",
    );
    write(root, ".gitattributes", "*.big filter=lfs\n");
    write(root, "x.big", "not a pointer");
    for n in 0..300 {
        write(root, &format!("node_modules/p{n}/index.js"), "12345");
    }
    write(root, "one.log", "123");
    std::fs::create_dir(root.join("hollow")).unwrap();
    git(root, &["update-index", "--assume-unchanged", "a.txt"]);
    let not_sent = f.pack().await.unwrap().not_sent;
    assert_eq!(not_sent.ignored.names.names, ["node_modules/", "one.log"]);
    assert_eq!(not_sent.ignored.names.count, 2);
    assert_eq!(not_sent.ignored.bytes, 300 * 5 + 3);
    assert!(not_sent.ignored.bytes_complete);
    assert_eq!(not_sent.stashes, 2);
    assert_eq!(not_sent.branches.names, ["other"]);
    assert_eq!(not_sent.lfs_files, 1);
    assert_eq!(not_sent.empty_folders.names, ["hollow"]);
    assert_eq!(not_sent.unmarked_files, 1);
}

#[tokio::test]
async fn a_sha256_repository_moves() {
    let f = Fixture::with(&["--object-format=sha256"]);
    f.commit("more");
    write(&f.source, "a.txt", "changed");
    let (manifest, _) = f.move_it().await;
    assert_eq!(manifest.object_format, "sha256");
}

#[tokio::test]
async fn a_fingerprint_sees_every_change_whatever_the_times_say() {
    let f = Fixture::new();
    let root = &f.source;
    let mut seen = vec![fingerprint(root).await.unwrap()];
    let before = everything(root);
    assert_eq!(fingerprint(root).await.unwrap(), seen[0]);
    assert_eq!(everything(root), before);

    let mut changed = async |what: &str| {
        let now = fingerprint(root).await.unwrap();
        assert!(!seen.contains(&now), "{what}");
        seen.push(now);
    };
    // The same size and the same time.
    let file = root.join("a.txt");
    let time = std::fs::metadata(&file).unwrap().modified().unwrap();
    write(root, "a.txt", "a.txt two\n");
    let handle = std::fs::File::options().write(true).open(&file).unwrap();
    handle.set_modified(time).unwrap();
    changed("content").await;
    // Git itself goes by the time, and on Windows by nothing else.
    let later = time + std::time::Duration::from_secs(10);
    handle.set_modified(later).unwrap();
    drop(handle);
    git(root, &["add", "a.txt"]);
    changed("staged").await;
    write(root, "new", "");
    changed("a new file").await;
    git(root, &["add", "-N", "new"]);
    changed("an announced file").await;
    std::fs::remove_file(root.join("b.txt")).unwrap();
    changed("a deleted file").await;
    git(root, &["commit", "-qm", "two"]);
    changed("a commit").await;
    git(root, &["commit", "-q", "--amend", "-m", "three"]);
    changed("another commit of the same files").await;
    git(root, &["checkout", "-qb", "side"]);
    changed("another branch").await;
}

#[tokio::test]
async fn a_change_while_packing_is_tried_again_once() {
    let f = Fixture::new();
    let have = have(&f.target).await.unwrap();
    let calls = AtomicUsize::new(0);
    let change_until = |last: usize| {
        let calls = &calls;
        let file = f.source.join("a.txt");
        move || {
            let call = calls.fetch_add(1, Ordering::SeqCst);
            if call < last {
                std::fs::write(&file, format!("change {last} {call}")).unwrap();
            }
        }
    };
    let packed = pack_within(&f.source, &have, &f.out, MAX_BYTES, &change_until(1)).await;
    let manifest = packed.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    f.unpack(&manifest, "move-1").await.unwrap();

    calls.store(0, Ordering::SeqCst);
    let packed = pack_within(&f.source, &have, &f.out, MAX_BYTES, &change_until(9)).await;
    assert_eq!(packed, Err(MoveError::Changed));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn the_same_move_again_answers_the_same_worktree_until_it_is_used() {
    let f = Fixture::new();
    write(&f.source, "a.txt", "changed");
    write(&f.source, ".gitignore", "*.log\n");
    let (manifest, first) = f.move_it().await;
    // What git ignores comes and goes without anybody working there.
    write(&first.path, "build.log", "x");
    let again = f.unpack(&manifest, "move-1").await.unwrap();
    assert!(again.already_there);
    assert_eq!((&again.path, &again.digest), (&first.path, &first.digest));
    let listed = git(&f.target, &["worktree", "list", "--porcelain"]);
    assert!(!listed.contains("locked"), "{listed}");
    assert!(!cleanup(&f.target, "move-1").await.unwrap());

    write(&first.path, "a.txt", "work");
    let refused = f.unpack(&manifest, "move-1").await;
    assert!(matches!(refused, Err(MoveError::AlreadyInUse(_))));
    assert!(!cleanup(&f.target, "move-1").await.unwrap());
    assert_eq!(std::fs::read(first.path.join("a.txt")).unwrap(), b"work");

    // Another id is another copy; the same id for other work is refused.
    let second = f.unpack(&manifest, "move-2").await.unwrap();
    assert_ne!(second.path, first.path);
    write(&f.source, "a.txt", "changed again");
    let other = f.pack().await.unwrap();
    assert_eq!(
        f.unpack(&other, "move-2").await,
        Err(MoveError::DifferentMove)
    );
}

#[tokio::test]
async fn a_failure_removes_what_was_made_and_nothing_else() {
    let f = Fixture::new();
    f.commit("more");
    write(&f.source, "new", "x");
    let manifest = f.pack().await.unwrap();
    for (spoil, named) in [
        (
            (|path: &Path| Ok(std::fs::write(path.join("new"), "y")?))
                as fn(&Path) -> super::Result<()>,
            "new",
        ),
        (
            |path| Ok(std::fs::remove_file(path.join("a.txt"))?),
            "a.txt",
        ),
        (|path| Ok(std::fs::write(path.join("extra"), "")?), "extra"),
        (
            |path| {
                git(path, &["add", "new"]);
                Ok(())
            },
            "new",
        ),
    ] {
        let failed = unpack_with(&f.target, &manifest, &f.out, "move-1", &f.trees, &spoil).await;
        assert_eq!(failed, Err(MoveError::NotIdentical(vec![named.into()])));
        f.assert_untouched();
    }
    f.unpack(&manifest, "move-1").await.unwrap();
}

#[tokio::test]
async fn what_a_crash_left_is_removed_and_the_move_can_be_made_again() {
    let f = Fixture::new();
    f.commit("more");
    write(&f.source, "new", "x");
    let manifest = f.pack().await.unwrap();
    // Dropped while the worktree is being checked, as a crash would.
    let stopped = |id: &'static str| {
        let (manifest, target) = (manifest.clone(), f.target.clone());
        let (out, trees) = (f.out.clone(), f.trees.clone());
        async move {
            let stop = |_: &Path| -> Result<()> { panic!("stop here") };
            unpack_with(&target, &manifest, &out, id, &trees, &stop).await
        }
    };
    assert!(
        tokio::spawn(stopped("move-1"))
            .await
            .unwrap_err()
            .is_panic()
    );
    let left = f.trees.join("project/main");
    assert!(left.join("new").is_file());
    assert!(cleanup(&f.target, "move-1").await.unwrap());
    f.assert_untouched();
    assert!(!cleanup(&f.target, "move-1").await.unwrap());

    assert!(
        tokio::spawn(stopped("move-1"))
            .await
            .unwrap_err()
            .is_panic()
    );
    let arrived = f.unpack(&manifest, "move-1").await.unwrap();
    assert_eq!(arrived.path, paths::canonicalize(&left).unwrap());
    f.assert_same(&arrived.path);

    // A commit made in one that did not finish is somebody's work.
    assert!(
        tokio::spawn(stopped("move-2"))
            .await
            .unwrap_err()
            .is_panic()
    );
    let half = git(&f.target, &["worktree", "list", "--porcelain"]);
    let mut half = half
        .lines()
        .filter_map(|line| line.strip_prefix("worktree "));
    let half = PathBuf::from(half.next_back().unwrap());
    git(&half, &["commit", "-qm", "work", "--allow-empty"]);
    let refused = cleanup(&f.target, "move-2").await;
    assert!(matches!(refused, Err(MoveError::AlreadyInUse(_))));
    assert!(half.is_dir());
}

#[tokio::test]
async fn a_worktree_that_was_deleted_can_arrive_again() {
    let f = Fixture::new();
    let (manifest, first) = f.move_it().await;
    let path = first.path.to_str().unwrap();
    git(&f.target, &["worktree", "remove", "--force", path]);
    let again = f.unpack(&manifest, "move-1").await.unwrap();
    assert!(!again.already_there);
    // The branch was kept, so it needs another name.
    assert_ne!(again.branch, first.branch);
}

#[tokio::test]
async fn no_hook_or_filter_of_the_target_runs() {
    let f = Fixture::new();
    write(&f.source, ".gitattributes", "* filter=evil\n");
    write(&f.source, "x", "x");
    let ran = f.out.with_file_name("ran");
    let run = format!("touch '{}'; cat", ran.to_str().unwrap().replace('\\', "/"));
    git(&f.target, &["config", "filter.evil.smudge", &run]);
    git(&f.target, &["config", "filter.evil.clean", &run]);
    git(&f.target, &["config", "filter.evil.required", "true"]);
    git(&f.target, &["config", "core.fsmonitor", &run]);
    for hook in [
        "post-checkout",
        "reference-transaction",
        "post-index-change",
    ] {
        let file = format!(".git/hooks/{hook}");
        write(&f.target, &file, format!("#!/bin/sh\n{run}\n"));
        #[cfg(unix)]
        std::fs::set_permissions(
            f.target.join(file),
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )
        .unwrap();
    }
    let manifest = f.pack().await.unwrap();
    f.unpack(&manifest, "move-1").await.unwrap();
    assert!(!ran.exists());
}

#[tokio::test]
async fn what_only_the_target_ignores_arrives_too() {
    let f = Fixture::new();
    write(&f.target, ".git/info/exclude", "*.new\na.txt\n");
    write(&f.source, "x.new", "x");
    git(&f.source, &["rm", "-q", "--cached", "a.txt"]);
    let manifest = f.pack().await.unwrap();
    let arrived = f.unpack(&manifest, "move-1").await.unwrap();
    assert_eq!(files(&arrived.path, &f.source), files(&f.source, &f.source));
    assert!(f.unpack(&manifest, "move-1").await.unwrap().already_there);
}

#[tokio::test]
async fn a_file_too_large_for_memory_arrives() {
    let f = Fixture::new();
    let large: Vec<u8> = (0..super::git::IN_MEMORY as usize + 5)
        .map(|n| (n / 4096) as u8)
        .collect();
    write(&f.source, "dir/large", &large);
    write(&f.source, "dir/small", "x");
    f.move_it().await;
}

#[tokio::test]
async fn a_look_says_what_would_be_sent_and_what_stays() {
    let f = Fixture::new();
    let root = &f.source;
    write(root, ".gitignore", "*.env\n");
    write(root, "a.txt", "changed\n");
    write(root, "my.env", "TOKEN");
    std::fs::remove_file(root.join("b.txt")).unwrap();
    git(root, &["commit", "-qm", "own", "--allow-empty"]);
    git(root, &["tag", "own"]);
    let before = everything(root);
    let seen = look(&root.join("dir")).await.unwrap();
    assert_eq!(everything(root), before);
    assert_eq!(
        paths::git_argument(&seen.root).unwrap(),
        paths::git_argument(root).unwrap()
    );
    assert_eq!(seen.branch.as_deref(), Some("main"));
    assert_eq!(seen.changed_files, 3);
    assert_eq!(seen.changed_bytes, 14);
    assert_eq!(seen.stays_behind.ignored.names.names, ["my.env"]);
    // Which commits are sent is known once a target says what it has. Until
    // then nothing is said of what only they have.
    let mut manifest = f.pack().await.unwrap();
    assert_eq!(seen.stays_behind.tags, Names::default());
    assert_eq!(std::mem::take(&mut manifest.not_sent.tags).names, ["own"]);
    assert_eq!(manifest.not_sent, seen.stays_behind);
}

#[tokio::test]
async fn only_an_untouched_worktree_is_discarded() {
    let f = Fixture::new();
    write(&f.source, ".gitignore", "*.log\n");
    write(&f.source, "a.txt", "changed\n");
    write(&f.source, "closed/key", "private\n");
    #[cfg(unix)]
    for (path, mode) in [("a.txt", 0o600), ("closed", 0o700)] {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::Permissions::from_mode(mode);
        std::fs::set_permissions(f.source.join(path), mode).unwrap();
    }
    let manifest = f.pack().await.unwrap();
    #[cfg(unix)]
    assert_eq!(manifest.private, ["a.txt", "closed"]);
    let tree = f.unpack(&manifest, "move-1").await.unwrap();
    discard(&f.target, "move-1", None).await.unwrap();
    assert!(!tree.path.exists());
    // A move this machine knows nothing of.
    discard(&f.target, "nothing", None).await.unwrap();
    type Touch = fn(&Path);
    let touches: [Touch; 4] = [
        |tree| write(tree, "a.txt", "mine\n"),
        |tree| write(tree, "own.log", "mine"),
        |tree| {
            git(tree, &["add", "a.txt"]);
        },
        |tree| {
            git(tree, &["commit", "-qam", "mine"]);
        },
    ];
    for (n, touch) in touches.into_iter().enumerate() {
        for traced in [true, false] {
            let id = format!("move-{n}-{traced}");
            let tree = f.unpack(&manifest, &id).await.unwrap();
            let left = traces(&tree.path).await.unwrap();
            let left = traced.then_some(left.as_str());
            touch(&tree.path);
            let kept = discard(&f.target, &id, left).await;
            assert!(matches!(kept, Err(MoveError::AlreadyInUse(_))), "{kept:?}");
            assert!(tree.path.exists());
            // By a person, so that the last check sees what a move leaves.
            let path = tree.path.to_str().unwrap();
            git(&f.target, &["worktree", "remove", "--force", path]);
            git(&f.target, &["branch", "-D", &tree.branch]);
            discard(&f.target, &id, left).await.unwrap();
        }
    }
    // What the setup made was there when this hub was last there.
    let tree = f.unpack(&manifest, "move-2").await.unwrap();
    write(&tree.path, "setup.log", "x");
    let left = traces(&tree.path).await.unwrap();
    assert!(discard(&f.target, "move-2", None).await.is_err());
    discard(&f.target, "move-2", Some(&left)).await.unwrap();
    discard(&f.target, "move-2", Some(&left)).await.unwrap();
    f.assert_untouched();
}

#[test]
fn the_rows_of_moved_sessions_say_so() {
    use super::journal::{Elsewhere, Source, Store, Target};
    use crate::services::sessions::snapshots::SnapshotEnricher;
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let place = |session: &str, at| Elsewhere {
        hub: Some("box".into()),
        session_id: session.into(),
        at,
    };
    let source = |id: &str, released| Source {
        id: id.into(),
        owner: String::new(),
        session_id: "old".into(),
        at: 1,
        packed: None,
        released,
    };
    let store = Store::open(dir.path()).unwrap();
    let rows = [
        source("1", Some(Released::ContinuedOn(place("first", 1)))),
        source("2", Some(Released::ContinuedOn(place("second", 2)))),
        source("3", Some(Released::Changed)),
        source("4", None),
    ];
    let target = Target {
        id: "5".into(),
        owner: String::new(),
        at: 1,
        project: dir.path().into(),
        digest: String::new(),
        size: 0,
        from: place("theirs", 3),
        arrived: None,
        session_id: Some("new".into()),
        started: true,
        untold: false,
    };
    store
        .source
        .change(|all| {
            all.extend(rows.map(|row| (row.id.clone(), row)));
            Ok(())
        })
        .unwrap();
    store
        .target
        .change(|all| {
            all.insert("5".into(), target);
            Ok(())
        })
        .unwrap();
    // As after a restart.
    let marks = Marks::default();
    marks.load(&Store::open(dir.path()).unwrap());
    assert_eq!(
        marks.enrich_snapshot(json!({"sessionId": "old"})),
        json!({"sessionId": "old", "continuedOn": {"hub": "box", "sessionId": "second", "at": 2}})
    );
    assert_eq!(
        marks.enrich_snapshot(json!({"sessionId": "new"}))["movedFrom"]["sessionId"],
        "theirs"
    );
    let other = json!({"sessionId": "other"});
    assert_eq!(marks.enrich_snapshot(other.clone()), other);
    let mut changes = marks.take_changes().unwrap();
    assert_eq!(changes.try_recv().unwrap(), "old");
}
