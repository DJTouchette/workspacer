//! What the target does with a manifest or data no honest hub would send, and
//! with a project the work does not fit.
use super::*;
use crate::services::topology::session_move::{names, scan::hex};
use sha2::Digest;

/// Offer it, and see that it leaves nothing behind.
async fn refused(f: &Fixture, manifest: &Manifest) -> MoveError {
    let error = f.unpack(manifest, "move-1").await.unwrap_err();
    f.assert_untouched();
    let stray = f.trees.with_file_name("stray");
    assert!(!stray.exists());
    error
}

/// A manifest whose working state is these entries (`mode`, path, content).
/// Built by hand, as a hostile sender would: `git mktree` takes any name.
async fn hostile(f: &Fixture, entries: &[(&str, &str, &str)]) -> Manifest {
    let mut manifest = f.pack().await.unwrap();
    let root = &f.source;
    let store = root.join(".git/objects");
    let add = |kind: &str, content: &[u8]| {
        let mut all = format!("{kind} {}\0", content.len()).into_bytes();
        all.extend(content);
        let id = hex(&sha1::Sha1::digest(&all));
        let folder = store.join(&id[..2]);
        std::fs::create_dir_all(&folder).unwrap();
        let file = std::fs::File::create(folder.join(&id[2..])).unwrap();
        let mut writer = flate2::write::ZlibEncoder::new(file, flate2::Compression::fast());
        std::io::Write::write_all(&mut writer, &all).unwrap();
        writer.finish().unwrap();
        id
    };
    let raw = |id: &str| {
        let byte = |at| u8::from_str_radix(&id[at..at + 2], 16).unwrap();
        (0..id.len()).step_by(2).map(byte).collect::<Vec<u8>>()
    };
    let mut tree = Vec::new();
    manifest.files.clear();
    for (mode, path, content) in entries {
        // Folders are named by the tree they hold: `folder>file`.
        let (name, mode, id) = match path.split_once('>') {
            None => (*path, *mode, add("blob", content.as_bytes())),
            Some((folder, file)) => {
                let blob = add("blob", content.as_bytes());
                let mut inner = format!("{mode} {file}\0").into_bytes();
                inner.extend(raw(&blob));
                (folder, "40000", add("tree", &inner))
            }
        };
        tree.extend(format!("{mode} {name}\0").bytes());
        tree.extend(raw(&id));
        manifest.files.push(SentFile {
            path: path.replace('>', "/"),
            kind: if mode == "120000" {
                FileKind::Link
            } else {
                FileKind::File
            },
            size: content.len() as u64,
            sha256: hex(&sha2::Sha256::digest(content)),
        });
    }
    manifest.working_tree = add("tree", &tree);
    manifest.deleted = ["a.txt", "b.txt", "dir/c.txt", "dir/d.txt"]
        .map(str::to_owned)
        .to_vec();
    let trees = [&manifest.working_tree, &manifest.staged_tree].map(String::clone);
    repack(f, &mut manifest, &trees);
    manifest
}

/// Make the data file again, with only what these objects need.
fn repack(f: &Fixture, manifest: &mut Manifest, wanted: &[String]) {
    let list = f.out.join("wanted");
    std::fs::write(&list, wanted.join("\n") + "\n").unwrap();
    let out = std::process::Command::new("git")
        .current_dir(&f.source)
        .args(["pack-objects", "--revs", "--stdout", "-q"])
        .stdin(std::fs::File::open(&list).unwrap())
        .output()
        .unwrap();
    assert!(out.status.success(), "{:?}", out);
    std::fs::remove_file(&list).unwrap();
    replace_data(f, manifest, &out.stdout);
}
fn replace_data(f: &Fixture, manifest: &mut Manifest, data: &[u8]) {
    let file = f.out.join(DATA_FILE);
    let _ = std::fs::remove_file(&file);
    std::fs::write(file, data).unwrap();
    manifest.data.size = data.len() as u64;
    manifest.data.sha256 = hex(&sha2::Sha256::digest(data));
}

#[tokio::test]
async fn names_that_leave_the_worktree_are_never_written() {
    for path in [
        "..>stray",
        ".git>config",
        ".GIT>hooks",
        "git~1>config",
        ".git ",
        ".g\u{200c}it>config",
        "../../../stray",
        "/stray",
    ] {
        let f = Fixture::new();
        let manifest = hostile(&f, &[("100644", path, "evil")]).await;
        let error = refused(&f, &manifest).await;
        assert!(
            matches!(error, MoveError::Damaged(_) | MoveError::BadPath { .. }),
            "{path}: {error:?}"
        );
    }
}

#[tokio::test]
async fn nothing_is_written_through_a_link() {
    let f = Fixture::new();
    let entries = [
        ("120000", "link", "../../.."),
        ("100644", "link>stray", "evil"),
    ];
    let manifest = hostile(&f, &entries).await;
    let error = refused(&f, &manifest).await;
    assert!(matches!(error, MoveError::Damaged(_)), "{error:?}");
}

#[tokio::test]
async fn by_hand_made_trees_work_when_they_are_honest() {
    // So that the refusals above are for the reason they say.
    let f = Fixture::new();
    let mut manifest = hostile(&f, &[("100644", "folder>file", "fine")]).await;
    let error = refused(&f, &manifest).await;
    // Everything fits but the digest, which only the original can give.
    let unnamed = "something the list of files does not name";
    assert_eq!(error, MoveError::NotIdentical(vec![unnamed.into()]));
    manifest.files[0].size += 1;
    let error = refused(&f, &manifest).await;
    assert!(matches!(error, MoveError::Damaged(_)), "{error:?}");
}

#[tokio::test]
async fn data_that_was_tampered_with() {
    let f = Fixture::new();
    f.commit("more");
    write(&f.source, "new", "x");
    let manifest = f.pack().await.unwrap();
    let file = f.out.join(DATA_FILE);
    let good = std::fs::read(&file).unwrap();

    let damaged = |error: MoveError, part: &str| {
        let MoveError::Damaged(why) = &error else {
            panic!("{error:?}");
        };
        assert!(why.contains(part), "{why}");
    };
    std::fs::remove_file(&file).unwrap();
    damaged(refused(&f, &manifest).await, "missing");
    std::fs::write(&file, &good[1..]).unwrap();
    damaged(refused(&f, &manifest).await, "another size");
    let mut bad = good.clone();
    bad[20] ^= 1;
    std::fs::write(&file, &bad).unwrap();
    damaged(refused(&f, &manifest).await, "not the one");
    // With a digest to match, it is still not a pack.
    let mut lying = manifest.clone();
    replace_data(&f, &mut lying, &bad);
    damaged(refused(&f, &lying).await, "do not hold up");
    // A whole pack, without the files.
    let mut lying = manifest.clone();
    repack(&f, &mut lying, std::slice::from_ref(&manifest.head));
    let error = refused(&f, &lying).await;
    assert!(matches!(error, MoveError::Damaged(_)), "{error:?}");

    replace_data(&f, &mut lying, &good);
    f.unpack(&manifest, "move-1").await.unwrap();
}

#[tokio::test]
async fn a_manifest_that_does_not_say_what_is_in_the_data() {
    let f = Fixture::new();
    f.commit("more");
    write(&f.source, "new", "x");
    let good = f.pack().await.unwrap();
    let change = |change: &dyn Fn(&mut Manifest)| {
        let mut manifest = good.clone();
        change(&mut manifest);
        manifest
    };
    let head = good.head.clone();
    let hostile = [
        change(&|m| m.head = "--upload-pack=x".into()),
        change(&|m| m.head = "0".repeat(40)),
        change(&|m| m.head = m.working_tree.clone()),
        change(&|m| m.bases = vec!["--all".into()]),
        change(&|m| m.bases.clear()),
        change(&|m| m.staged_tree = head.clone()),
        change(&|m| m.branch = Some("a\nb".into())),
        change(&|m| m.data.name = "../../etc/passwd".into()),
        change(&|m| m.files.clear()),
        change(&|m| m.files[0].path = "other".into()),
        change(&|m| m.deleted.push("a.txt".into())),
        change(&|m| m.intent_to_add.push("a.txt".into())),
        change(&|m| m.subfolder = "../..".into()),
        change(&|m| m.private.push("other".into())),
    ];
    for manifest in hostile {
        let error = refused(&f, &manifest).await;
        let named = matches!(error, MoveError::Damaged(_) | MoveError::BadPath { .. });
        assert!(named, "{error:?}");
    }
    let wrong = change(&|m| m.files[0].sha256 = "0".repeat(64));
    let expected = MoveError::NotIdentical(vec!["new".into()]);
    assert_eq!(refused(&f, &wrong).await, expected);
    let wrong = change(&|m| m.version = 2);
    assert_eq!(refused(&f, &wrong).await, MoveError::UnknownVersion(2));
    let wrong = change(&|m| m.files[0].size = u64::MAX);
    let error = refused(&f, &wrong).await;
    assert!(matches!(error, MoveError::TooLarge { .. }));
    // A name that git or a shell could trip over only names the new branch.
    let odd = change(&|m| m.branch = Some("--force; $(x) ../..".into()));
    let arrived = f.unpack(&odd, "move-1").await.unwrap();
    let trees = paths::canonicalize(&f.trees).unwrap();
    assert!(arrived.path.starts_with(trees), "{arrived:?}");
    assert!(arrived.branch.starts_with("wks/"), "{arrived:?}");
}

#[tokio::test]
async fn ids_that_are_not_plain() {
    let f = Fixture::new();
    let manifest = f.pack().await.unwrap();
    let long = "a".repeat(65);
    for id in ["", "../x", "a.b", "A", "-x", "a b", &long] {
        let unpacked = f.unpack(&manifest, id).await;
        assert_eq!(unpacked, Err(MoveError::BadMoveId), "{id:?}");
        assert_eq!(cleanup(&f.target, id).await, Err(MoveError::BadMoveId));
    }
}

#[tokio::test]
async fn a_project_the_work_does_not_fit() {
    let f = Fixture::new();
    let two = f.commit("two");
    let mut manifest = f.pack().await.unwrap();
    manifest.bases = vec![two.clone()];
    let missing = MoveError::MissingCommits(vec![two]);
    assert_eq!(refused(&f, &manifest).await, missing);

    let f = Fixture::new();
    let mut manifest = f.pack().await.unwrap();
    manifest.object_format = "sha256".into();
    let error = refused(&f, &manifest).await;
    assert!(matches!(error, MoveError::ObjectFormat { .. }));

    let manifest = f.pack().await.unwrap();
    git(&f.target, &["sparse-checkout", "set", "dir"]);
    assert_eq!(refused(&f, &manifest).await, MoveError::SparseCheckout);
}

#[cfg(unix)]
#[tokio::test]
async fn a_subfolder_never_leads_through_a_link() {
    let f = Fixture::new();
    std::os::unix::fs::symlink("../..", f.source.join("out")).unwrap();
    std::os::unix::fs::symlink("dir", f.source.join("in")).unwrap();
    let mut manifest = f.pack().await.unwrap();
    for (n, subfolder) in ["out", "out/project", "in"].into_iter().enumerate() {
        manifest.subfolder = subfolder.into();
        let arrived = f.unpack(&manifest, &format!("move-{n}")).await.unwrap();
        assert!(arrived.subfolder_missing, "{subfolder}");
        assert_eq!(arrived.folder, arrived.path);
    }
}

#[tokio::test]
async fn a_partial_clone_is_called_one_when_it_lacks_files() {
    let mut f = Fixture::new();
    git(&f.source, &["config", "uploadpack.allowFilter", "true"]);
    let partial = f.out.with_file_name("partial");
    let url = format!("file://{}", f.source.display());
    let path = partial.to_str().unwrap();
    let args = ["clone", "-qn", "--filter=blob:none", &url, path];
    git(&f.source, &args);
    f.target = partial;
    f.commit("more");
    let manifest = f.pack().await.unwrap();
    let unpacked = f.unpack(&manifest, "move-1").await;
    assert_eq!(unpacked, Err(MoveError::PartialClone));
    // What the error says to do is enough, where this git can do it.
    if try_git(&f.target, &["fetch", "-q", "--refetch", "--no-filter"]).0 {
        f.unpack(&manifest, "move-1").await.unwrap();
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn names_that_differ_in_case_need_a_file_system_that_does_too() {
    let f = Fixture::new();
    write(&f.source, "A.txt", "another file");
    f.move_it().await;
    let names = ["a.txt", "A.txt"].into_iter();
    assert!(names::colliding(names).is_some());
}
